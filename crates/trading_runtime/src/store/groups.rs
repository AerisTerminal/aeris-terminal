use super::{
    BTreeMap, BracketStrategyTemplate, BracketTarget, BracketView, BracketViewStatus,
    BreakEvenRule, ClientOrderId, Connection, InstrumentId, StepTx, TradingAccountId, TradingStore,
    TrailingStopRule, database_error, fixed, params,
};
use crate::core::{GroupKind, GroupLeg, GroupStatus, LegRole, OrderGroup, StopManagement};

/// Write a newly owned group after its parent and children, in their shared order step, or
/// replace its row when the group owner advances its status or a leg's offset. Historical
/// groups use the idempotent migration transaction instead.
pub(super) fn upsert_order_group(
    connection: &Connection,
    group: &OrderGroup,
) -> Result<(), String> {
    group
        .validate()
        .map_err(|error| format!("invalid order group: {error:?}"))?;
    // Member presence is enforced while a group can still drive behavior; a terminal group
    // is a historical fact and must stay writable after startup recovery retires a group
    // whose member order was torn away.
    let enforce_members = matches!(group.status, GroupStatus::Pending | GroupStatus::Active);
    if enforce_members {
        for order_id in group
            .entry
            .iter()
            .chain(group.legs.iter().map(|leg| &leg.order_id))
        {
            let matches_scope: i64 = connection
                .query_row(
                    "SELECT count(*) FROM orders
                     WHERE id=?1 AND account_id=?2 AND instrument_id=?3",
                    params![
                        order_id.as_str(),
                        group.account_id.as_str(),
                        group.instrument_id.as_str()
                    ],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            if matches_scope != 1 {
                return Err("order group member is missing or belongs to another scope".into());
            }
        }
    }
    write_group_row(connection, group).map_err(database_error)?;
    replace_group_legs(connection, group).map_err(database_error)
}

fn write_group_row(connection: &Connection, group: &OrderGroup) -> rusqlite::Result<()> {
    let (kind, status) = (
        match group.kind {
            GroupKind::Bracket => "bracket",
            GroupKind::Oco => "oco",
            GroupKind::Protection => "protection",
        },
        match group.status {
            GroupStatus::Pending => "pending",
            GroupStatus::Active => "active",
            GroupStatus::Completed => "completed",
            GroupStatus::Cancelled => "cancelled",
        },
    );
    let management = serde_json::json!({
        "trailing": group.management.trailing,
        "break_even": group.management.break_even,
        "entry_price": group.management.entry_price.map(|price| serde_json::json!({
            "units": price.units(),
            "scale": price.scale(),
        })),
    });
    connection.execute(
        "INSERT INTO order_groups(group_id,account_id,instrument_id,kind,status,
                entry_order_id,management_json,template_id,template_revision,revision)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(group_id) DO UPDATE SET status=excluded.status,
                entry_order_id=excluded.entry_order_id,
                management_json=excluded.management_json,
                template_id=excluded.template_id,
                template_revision=excluded.template_revision,
                revision=excluded.revision",
        params![
            group.group_id,
            group.account_id.as_str(),
            group.instrument_id.as_str(),
            kind,
            status,
            group.entry.as_ref().map(aeris_trading::OrderId::as_str),
            management.to_string(),
            group.template.as_ref().map(|(id, _)| id.as_str()),
            group.template.as_ref().map(|(_, revision)| revision),
            group.revision,
        ],
    )?;
    Ok(())
}

fn replace_group_legs(connection: &Connection, group: &OrderGroup) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM order_group_legs WHERE group_id=?1",
        [&group.group_id],
    )?;
    for leg in &group.legs {
        let (role, index) = match leg.role {
            LegRole::StopLoss => ("stop_loss", None),
            LegRole::TakeProfit { index } => ("take_profit", Some(index)),
        };
        connection.execute(
            "INSERT INTO order_group_legs(group_id,order_id,role,target_index,
                    offset_ticks,allocation_percent) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                group.group_id,
                leg.order_id.as_str(),
                role,
                index,
                leg.offset_ticks,
                leg.allocation_percent,
            ],
        )?;
    }
    Ok(())
}

impl TradingStore {
    pub(super) fn ensure_default_strategy_templates(&self) -> Result<(), String> {
        for template in [
            BracketStrategyTemplate {
                template_id: "managed-bracket".to_string(),
                revision: 1,
                name: "Managed stop + target".to_string(),
                stop_offset_ticks: 8,
                targets: vec![BracketTarget {
                    offset_ticks: 8,
                    quantity_percent: 100,
                }],
                trailing_stop: Some(TrailingStopRule {
                    activation_ticks: 12,
                    distance_ticks: 6,
                }),
                break_even: Some(BreakEvenRule {
                    activation_ticks: 8,
                    offset_ticks: 1,
                }),
                enabled: true,
            },
            BracketStrategyTemplate {
                template_id: "managed-scale-out".to_string(),
                revision: 1,
                name: "Managed 50/50 scale-out".to_string(),
                stop_offset_ticks: 8,
                targets: vec![
                    BracketTarget {
                        offset_ticks: 8,
                        quantity_percent: 50,
                    },
                    BracketTarget {
                        offset_ticks: 16,
                        quantity_percent: 50,
                    },
                ],
                trailing_stop: Some(TrailingStopRule {
                    activation_ticks: 12,
                    distance_ticks: 6,
                }),
                break_even: Some(BreakEvenRule {
                    activation_ticks: 8,
                    offset_ticks: 1,
                }),
                enabled: true,
            },
        ] {
            Self::write_strategy_template(&self.connection, &template)?;
        }
        Ok(())
    }
}

impl TradingStore {
    pub(crate) fn put_strategy_template(
        &self,
        template: &BracketStrategyTemplate,
    ) -> Result<(), String> {
        let transaction = StepTx::begin_shared(&self.connection).map_err(database_error)?;
        Self::write_strategy_template(&transaction, template)?;
        transaction.commit().map_err(database_error)
    }

    fn write_strategy_template(
        connection: &Connection,
        template: &BracketStrategyTemplate,
    ) -> Result<(), String> {
        template.validate()?;
        let targets = serde_json::to_string(&template.targets)
            .map_err(|error| format!("strategy targets could not be encoded: {error}"))?;
        connection
            .execute(
                "INSERT INTO strategy_templates(template_id, revision, name, stop_offset_ticks,
                    targets_json, trailing_activation_ticks, trailing_distance_ticks,
                    break_even_activation_ticks, break_even_offset_ticks, enabled)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(template_id) DO UPDATE SET revision=excluded.revision,
                    name=excluded.name, stop_offset_ticks=excluded.stop_offset_ticks,
                    targets_json=excluded.targets_json,
                    trailing_activation_ticks=excluded.trailing_activation_ticks,
                    trailing_distance_ticks=excluded.trailing_distance_ticks,
                    break_even_activation_ticks=excluded.break_even_activation_ticks,
                    break_even_offset_ticks=excluded.break_even_offset_ticks,
                    enabled=excluded.enabled
                 WHERE excluded.revision > strategy_templates.revision",
                params![
                    template.template_id,
                    template.revision,
                    template.name,
                    template.stop_offset_ticks,
                    targets,
                    template.trailing_stop.map(|rule| rule.activation_ticks),
                    template.trailing_stop.map(|rule| rule.distance_ticks),
                    template.break_even.map(|rule| rule.activation_ticks),
                    template.break_even.map(|rule| rule.offset_ticks),
                    i64::from(template.enabled),
                ],
            )
            .map_err(database_error)?;
        Ok(())
    }

    /// Persist a group transition outside an order step (startup alignment). Group-owned
    /// lifecycle writes ride the quote and order steps instead.
    pub(crate) fn put_order_group_projection(&self, group: &OrderGroup) -> Result<(), String> {
        upsert_order_group(&self.connection, group)
    }

    pub(super) fn load_order_groups(&self) -> Result<BTreeMap<String, OrderGroup>, String> {
        let mut groups = BTreeMap::new();
        let mut statement = self
            .connection
            .prepare(
                "SELECT group_id, account_id, instrument_id, kind, status, entry_order_id,
                    management_json, template_id, template_revision, revision
                 FROM order_groups ORDER BY group_id",
            )
            .map_err(database_error)?;
        let mut rows = statement.query([]).map_err(database_error)?;
        let mut leg_statement = self
            .connection
            .prepare(
                "SELECT order_id, role, target_index, offset_ticks, allocation_percent
                 FROM order_group_legs WHERE group_id=?1
                 ORDER BY role, target_index, order_id",
            )
            .map_err(database_error)?;
        while let Some(row) = rows.next().map_err(database_error)? {
            let stored = StoredGroupRow::decode(row)?;
            let legs = leg_statement
                .query_map([&stored.group_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<u8>>(2)?,
                        row.get::<_, Option<u32>>(3)?,
                        row.get::<_, Option<u8>>(4)?,
                    ))
                })
                .map_err(database_error)?
                .map(|row| decode_group_leg(row.map_err(database_error)?))
                .collect::<Result<Vec<_>, String>>()?;
            let group = build_order_group(stored, legs)?;
            groups.insert(group.group_id.clone(), group);
        }
        Ok(groups)
    }
}

/// Decodes one stored group leg row, rejecting unknown role shapes.
fn decode_group_leg(
    row: (String, String, Option<u8>, Option<u32>, Option<u8>),
) -> Result<GroupLeg, String> {
    let (order_id, role, target_index, offset_ticks, allocation_percent) = row;
    let role = match (role.as_str(), target_index) {
        ("stop_loss", None) => LegRole::StopLoss,
        ("take_profit", Some(index)) => LegRole::TakeProfit { index },
        _ => return Err("stored order group leg role is invalid".to_string()),
    };
    Ok(GroupLeg {
        order_id: aeris_trading::OrderId::try_new(order_id).map_err(|error| error.to_string())?,
        role,
        offset_ticks,
        allocation_percent,
    })
}

/// One decoded group row, before its legs attach.
struct StoredGroupRow {
    group_id: String,
    account_id: String,
    instrument_id: String,
    kind: GroupKind,
    status: GroupStatus,
    entry_order_id: Option<String>,
    management: StopManagement,
    template_id: Option<String>,
    template_revision: Option<u32>,
    revision: u32,
}

impl StoredGroupRow {
    fn decode(row: &rusqlite::Row<'_>) -> Result<Self, String> {
        let group_id = row.get::<_, String>(0).map_err(database_error)?;
        let account_id = row.get::<_, String>(1).map_err(database_error)?;
        let instrument_id = row.get::<_, String>(2).map_err(database_error)?;
        let kind = row.get::<_, String>(3).map_err(database_error)?;
        let status = row.get::<_, String>(4).map_err(database_error)?;
        let entry_order_id = row.get::<_, Option<String>>(5).map_err(database_error)?;
        let management = row.get::<_, String>(6).map_err(database_error)?;
        let template_id = row.get::<_, Option<String>>(7).map_err(database_error)?;
        let template_revision = row.get::<_, Option<u32>>(8).map_err(database_error)?;
        let revision = row.get::<_, u32>(9).map_err(database_error)?;
        let management: StopManagement = serde_json::from_str::<ManagementJson>(&management)
            .map_err(|error| {
                format!("stored order group management could not be decoded: {error}")
            })?
            .decode()?;
        let kind = match kind.as_str() {
            "bracket" => GroupKind::Bracket,
            "oco" => GroupKind::Oco,
            "protection" => GroupKind::Protection,
            _ => return Err("stored order group kind is invalid".to_string()),
        };
        let status = match status.as_str() {
            "pending" => GroupStatus::Pending,
            "active" => GroupStatus::Active,
            "completed" => GroupStatus::Completed,
            "cancelled" => GroupStatus::Cancelled,
            _ => return Err("stored order group status is invalid".to_string()),
        };
        Ok(Self {
            group_id,
            account_id,
            instrument_id,
            kind,
            status,
            entry_order_id,
            management,
            template_id,
            template_revision,
            revision,
        })
    }
}

/// Rebuilds one stored group from its decoded row and legs, validating it before it enters
/// owner memory.
fn build_order_group(row: StoredGroupRow, legs: Vec<GroupLeg>) -> Result<OrderGroup, String> {
    let template = match (row.template_id, row.template_revision) {
        (Some(id), Some(revision)) => Some((id, revision)),
        (None, None) => None,
        _ => return Err("stored order group template is incomplete".to_string()),
    };
    let group = OrderGroup {
        group_id: row.group_id,
        account_id: TradingAccountId::try_new(row.account_id).map_err(|error| error.to_string())?,
        instrument_id: InstrumentId::try_new(row.instrument_id)
            .map_err(|error| error.to_string())?,
        kind: row.kind,
        status: row.status,
        entry: row
            .entry_order_id
            .map(aeris_trading::OrderId::try_new)
            .transpose()
            .map_err(|error| error.to_string())?,
        legs,
        management: row.management,
        template,
        revision: row.revision,
    };
    group
        .validate()
        .map_err(|error| format!("stored order group is invalid: {error:?}"))?;
    Ok(group)
}

/// Storage form of a group's stop-management rules.
#[derive(serde::Deserialize)]
struct ManagementJson {
    trailing: Option<TrailingStopRule>,
    break_even: Option<BreakEvenRule>,
    #[serde(default)]
    entry_price: Option<EntryPriceJson>,
}

#[derive(serde::Deserialize)]
struct EntryPriceJson {
    units: i64,
    scale: u8,
}

impl ManagementJson {
    fn decode(self) -> Result<StopManagement, String> {
        Ok(StopManagement {
            trailing: self.trailing,
            break_even: self.break_even,
            entry_price: self
                .entry_price
                .map(|price| fixed(price.units, price.scale))
                .transpose()?,
        })
    }
}

impl TradingStore {
    pub(super) fn load_strategy_templates(
        &self,
    ) -> Result<BTreeMap<String, BracketStrategyTemplate>, String> {
        let mut result = BTreeMap::new();
        let mut statement = self
            .connection
            .prepare(
                "SELECT template_id, revision, name, stop_offset_ticks, targets_json,
                    trailing_activation_ticks, trailing_distance_ticks,
                    break_even_activation_ticks, break_even_offset_ticks, enabled
                 FROM strategy_templates ORDER BY template_id",
            )
            .map_err(database_error)?;
        let mut rows = statement.query([]).map_err(database_error)?;
        while let Some(row) = rows.next().map_err(database_error)? {
            let template_id = row.get::<_, String>(0).map_err(database_error)?;
            let revision = row.get::<_, u32>(1).map_err(database_error)?;
            let name = row.get::<_, String>(2).map_err(database_error)?;
            let stop_offset_ticks = row.get::<_, u32>(3).map_err(database_error)?;
            let targets = row.get::<_, String>(4).map_err(database_error)?;
            let trailing_activation_ticks = row.get::<_, Option<u32>>(5).map_err(database_error)?;
            let trailing_distance_ticks = row.get::<_, Option<u32>>(6).map_err(database_error)?;
            let break_even_activation_ticks =
                row.get::<_, Option<u32>>(7).map_err(database_error)?;
            let break_even_offset_ticks = row.get::<_, Option<i32>>(8).map_err(database_error)?;
            let enabled = row.get::<_, i64>(9).map_err(database_error)?;
            let targets = serde_json::from_str::<Vec<BracketTarget>>(&targets)
                .map_err(|error| format!("strategy targets could not be decoded: {error}"))?;
            let trailing_stop = match (trailing_activation_ticks, trailing_distance_ticks) {
                (Some(activation_ticks), Some(distance_ticks)) => Some(TrailingStopRule {
                    activation_ticks,
                    distance_ticks,
                }),
                (None, None) => None,
                _ => return Err("stored strategy trailing rule is incomplete".to_string()),
            };
            let break_even = match (break_even_activation_ticks, break_even_offset_ticks) {
                (Some(activation_ticks), Some(offset_ticks)) => Some(BreakEvenRule {
                    activation_ticks,
                    offset_ticks,
                }),
                (None, None) => None,
                _ => return Err("stored strategy break-even rule is incomplete".to_string()),
            };
            let template = BracketStrategyTemplate {
                template_id: template_id.clone(),
                revision,
                name,
                stop_offset_ticks,
                targets,
                trailing_stop,
                break_even,
                enabled: enabled != 0,
            };
            template.validate()?;
            result.insert(template_id, template);
        }
        Ok(result)
    }

    /// Both pre-group protection tables still exist, so the group backfill and the awaiting
    /// conversion can read them.
    pub(crate) fn legacy_protection_tables_present(&self) -> Result<bool, String> {
        self.connection
            .query_row(
                "SELECT count(*) = 2 FROM sqlite_master
                 WHERE type = 'table' AND name IN ('managed_brackets', 'protective_orders')",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)
    }

    /// Removes legacy bracket rows whose group conversion committed; a no-op once the V24
    /// drop retired the tables.
    pub(crate) fn delete_legacy_brackets(&self, bracket_ids: &[String]) -> Result<(), String> {
        if bracket_ids.is_empty() || !self.legacy_protection_tables_present()? {
            return Ok(());
        }
        for bracket_id in bracket_ids {
            self.connection
                .execute(
                    "DELETE FROM managed_brackets WHERE bracket_id = ?1",
                    [bracket_id],
                )
                .map_err(database_error)?;
        }
        Ok(())
    }

    /// Awaiting legacy brackets not yet converted to groups; empty once the V24 drop landed.
    pub(crate) fn load_legacy_awaiting_brackets(&self) -> Result<Vec<BracketView>, String> {
        if !self.legacy_protection_tables_present()? {
            return Ok(Vec::new());
        }
        let mut result = Vec::new();
        let mut statement = self
            .connection
            .prepare(
                "SELECT bracket_id, template_json, entry_client_order_id,
                    stop_client_order_id, target_client_order_ids_json, status,
                    entry_price_units, entry_price_scale
                 FROM managed_brackets WHERE status = 'awaiting_entry' ORDER BY bracket_id",
            )
            .map_err(database_error)?;
        let mut rows = statement.query([]).map_err(database_error)?;
        while let Some(row) = rows.next().map_err(database_error)? {
            let bracket_id = row.get::<_, String>(0).map_err(database_error)?;
            let template = row.get::<_, String>(1).map_err(database_error)?;
            let entry_client_order_id = row.get::<_, String>(2).map_err(database_error)?;
            let stop_client_order_id = row.get::<_, Option<String>>(3).map_err(database_error)?;
            let target_client_order_ids = row.get::<_, String>(4).map_err(database_error)?;
            let status = row.get::<_, String>(5).map_err(database_error)?;
            let entry_price_units = row.get::<_, Option<i64>>(6).map_err(database_error)?;
            let entry_price_scale = row.get::<_, Option<u8>>(7).map_err(database_error)?;
            let target_client_order_ids =
                serde_json::from_str::<Vec<String>>(&target_client_order_ids)
                    .map_err(|error| {
                        format!("managed bracket targets could not be decoded: {error}")
                    })?
                    .into_iter()
                    .map(ClientOrderId::try_new)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| error.to_string())?;
            let template =
                serde_json::from_str::<BracketStrategyTemplate>(&template).map_err(|error| {
                    format!("managed bracket template could not be decoded: {error}")
                })?;
            let entry_price = entry_price_units
                .zip(entry_price_scale)
                .map(|(units, scale)| fixed(units, scale))
                .transpose()?;
            if entry_price_units.is_some() != entry_price_scale.is_some() {
                return Err("stored managed bracket entry price is incomplete".to_string());
            }
            let bracket = BracketView {
                bracket_id,
                template,
                entry_client_order_id: ClientOrderId::try_new(entry_client_order_id)
                    .map_err(|error| error.to_string())?,
                stop_client_order_id: stop_client_order_id
                    .map(ClientOrderId::try_new)
                    .transpose()
                    .map_err(|error| error.to_string())?,
                target_client_order_ids,
                status: BracketViewStatus::parse(&status)?,
                entry_price,
            };
            bracket.validate()?;
            result.push(bracket);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod group_step_tests {
    use super::*;
    use crate::core::{
        GroupKind, GroupLeg, GroupStatus, LegRole, OrderGroup, StopManagement, TradingRetention,
    };
    use crate::store::OrderStep;
    use aeris_instruments::InstrumentId;
    use aeris_trading::{OrderId, TradingAccountId};

    fn store_failing_on_last_leg() -> TradingStore {
        let connection = Connection::open_in_memory().expect("open test database");
        super::super::create_schema_at(&connection, 23);
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON;
             INSERT INTO accounts(id,display_name,environment,currency,currency_scale,venue_id)
             VALUES ('sim','Sanitized','simulated','USD',2,'aeris-sim');
             INSERT INTO instruments(id,price_scale,quantity_scale,contract_json)
             VALUES ('BTC-USDC',2,0,'{}');
             INSERT INTO orders(id,client_order_id,account_id,instrument_id,side,order_type,
                 time_in_force,quantity_units,quantity_scale,filled_units,filled_scale,
                 status,submitted_unix_nanos,provenance_json)
             VALUES ('entry','entry-client','sim','BTC-USDC','buy','limit','gtc',
                     1,0,0,0,'working',1,'{}'),
                    ('stop','stop-client','sim','BTC-USDC','sell','stop','gtc',
                     1,0,0,0,'inactive',1,'{}'),
                    ('target','target-client','sim','BTC-USDC','sell','limit','gtc',
                     1,0,0,0,'inactive',1,'{}');
             CREATE TRIGGER fail_last_leg BEFORE INSERT ON order_group_legs
             WHEN NEW.order_id='target' BEGIN SELECT RAISE(ABORT,'last leg failure'); END;",
            )
            .expect("execute test SQL batch");
        TradingStore {
            connection,
            retention: TradingRetention::default(),
        }
    }

    #[test]
    fn group_step_rolls_back_on_last_leg_and_retries_without_orphan_members() {
        let mut store = store_failing_on_last_leg();
        let mut step = OrderStep::new(1);
        step.groups.push(OrderGroup {
            group_id: "entry-client".into(),
            account_id: TradingAccountId::try_new("sim").expect("valid trading account id"),
            instrument_id: InstrumentId::try_new("BTC-USDC").expect("valid instrument id"),
            kind: GroupKind::Bracket,
            status: GroupStatus::Pending,
            entry: Some(OrderId::try_new("entry").expect("valid order id")),
            legs: vec![
                GroupLeg {
                    order_id: OrderId::try_new("stop").expect("valid order id"),
                    role: LegRole::StopLoss,
                    offset_ticks: Some(8),
                    allocation_percent: None,
                },
                GroupLeg {
                    order_id: OrderId::try_new("target").expect("valid order id"),
                    role: LegRole::TakeProfit { index: 0 },
                    offset_ticks: Some(8),
                    allocation_percent: Some(100),
                },
            ],
            management: StopManagement::default(),
            template: Some(("managed-bracket".into(), 1)),
            revision: 1,
        });
        let before = store.revision().expect("revision should succeed");
        assert!(store.commit_order_step(&step).is_err());
        for table in ["order_groups", "order_group_legs"] {
            assert_eq!(
                store
                    .connection
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                        .get::<_, i64>(0))
                    .expect("query test row"),
                0,
                "{table} must roll back"
            );
        }
        assert_eq!(store.revision().expect("revision should succeed"), before);
        store
            .connection
            .execute_batch("DROP TRIGGER fail_last_leg")
            .expect("execute test SQL batch");
        store
            .commit_order_step(&step)
            .expect("commit_order_step should succeed");
        assert_eq!(
            store
                .connection
                .query_row(
                    "SELECT count(*) FROM order_group_legs WHERE group_id='entry-client'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .expect("query test row"),
            2
        );
    }

    #[test]
    fn group_step_rejects_a_member_from_another_account() {
        let connection = Connection::open_in_memory().expect("open test database");
        super::super::create_schema_at(&connection, 23);
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON;
             INSERT INTO accounts(id,display_name,environment,currency,currency_scale,venue_id)
             VALUES ('sim','Sanitized','simulated','USD',2,'aeris-sim'),
                    ('other','Other','simulated','USD',2,'aeris-sim');
             INSERT INTO instruments(id,price_scale,quantity_scale,contract_json)
             VALUES ('BTC-USDC',2,0,'{}');
             INSERT INTO orders(id,client_order_id,account_id,instrument_id,side,order_type,
                 time_in_force,quantity_units,quantity_scale,filled_units,filled_scale,
                 status,submitted_unix_nanos,provenance_json)
             VALUES ('entry','entry-client','sim','BTC-USDC','buy','limit','gtc',
                     1,0,0,0,'working',1,'{}'),
                    ('stop','stop-client','sim','BTC-USDC','sell','stop','gtc',
                     1,0,0,0,'inactive',1,'{}'),
                    ('target','target-client','other','BTC-USDC','sell','limit','gtc',
                     1,0,0,0,'inactive',1,'{}');",
            )
            .expect("execute test SQL batch");
        let mut store = TradingStore {
            connection,
            retention: TradingRetention::default(),
        };
        let mut step = OrderStep::new(1);
        step.groups.push(OrderGroup {
            group_id: "cross-account".into(),
            account_id: TradingAccountId::try_new("sim").expect("valid trading account id"),
            instrument_id: InstrumentId::try_new("BTC-USDC").expect("valid instrument id"),
            kind: GroupKind::Bracket,
            status: GroupStatus::Pending,
            entry: Some(OrderId::try_new("entry").expect("valid order id")),
            legs: vec![
                GroupLeg {
                    order_id: OrderId::try_new("stop").expect("valid order id"),
                    role: LegRole::StopLoss,
                    offset_ticks: Some(8),
                    allocation_percent: None,
                },
                GroupLeg {
                    order_id: OrderId::try_new("target").expect("valid order id"),
                    role: LegRole::TakeProfit { index: 0 },
                    offset_ticks: Some(8),
                    allocation_percent: Some(100),
                },
            ],
            management: StopManagement::default(),
            template: Some(("managed-bracket".into(), 1)),
            revision: 1,
        });
        assert!(store.commit_order_step(&step).is_err());
        assert_eq!(
            store
                .connection
                .query_row("SELECT count(*) FROM order_groups", [], |row| row
                    .get::<_, i64>(0))
                .expect("query test row"),
            0
        );
    }
}
