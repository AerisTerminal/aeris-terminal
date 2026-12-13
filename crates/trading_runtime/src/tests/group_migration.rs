//! V19 awaiting brackets convert to group authority at startup: a priceable row gains real
//! Inactive legs at exactly the prices the legacy planned-leg projection showed, an
//! unpriceable row becomes a cancelled group with a recovery notice, and a failed conversion
//! rolls back for the next start.

use super::*;
use crate::clock::ManualClock;
use crate::store::TradingStore;
use rusqlite::Connection;
use std::sync::{Arc, Weak, atomic::AtomicBool, mpsc};

fn contract_json(tick: &serde_json::Value, grid: &serde_json::Value) -> String {
    serde_json::json!({
        "tick_size": tick,
        "point_value": {"units": 5_000, "scale": 2},
        "price_grid": grid,
        "instrument_class": "future",
        "order_quantity_increment": {"units": 1, "scale": 0},
        "currency": "USD",
        "expiry": null,
        "first_notice": null,
        "last_trade": null,
        "session_hours": [],
        "provenance": {
            "provider_id": "fixture",
            "provider_symbol": "ESZ6",
            "display_symbol": "ESZ6",
            "session_generation": 1
        }
    })
    .to_string()
}

fn template_json(id: &str, stop_ticks: u32, target_ticks: u32) -> String {
    serde_json::json!({
        "template_id": id,
        "revision": 3,
        "name": "Legacy bracket",
        "stop_offset_ticks": stop_ticks,
        "targets": [{"offset_ticks": target_ticks, "quantity_percent": 100}],
        "trailing_stop": null,
        "break_even": null,
        "enabled": true
    })
    .to_string()
}

/// The full V19 fixture of VAL-TRD-049: an awaiting-entry bracket, an unpriceable awaiting
/// bracket, an active bracket, a completed bracket, a cancelled bracket and a standalone
/// protective order.
fn write_v19_bracket_fixture(path: &std::path::Path, only_awaiting: bool) {
    write_v19_priced_fixture(path, only_awaiting, &UNIT_SHAPE);
}

/// Prices and scales for a V19 fixture variant. The unit shape mirrors the original ES-style
/// fixture; the desktop variant uses the live instrument's real scale so its rows obey the
/// runtime invariant that orders and quotes share the instrument's price scale.
struct V19FixtureShape {
    instrument: &'static str,
    price_scale: i32,
    quantity_scale: i32,
    two_quantity: i64,
    one_quantity: i64,
    entry: i64,
    stop: i64,
    target: i64,
    protect: i64,
}

const UNIT_SHAPE: V19FixtureShape = V19FixtureShape {
    instrument: "BTC-USDC",
    price_scale: 2,
    quantity_scale: 0,
    two_quantity: 2,
    one_quantity: 1,
    entry: 10_000,
    stop: 9_800,
    target: 10_200,
    protect: 9_900,
};

/// The same fixture with a caller-chosen shape, so desktop validation can seed a chartable
/// live instrument with prices near the current market.
fn write_v19_priced_fixture(path: &std::path::Path, only_awaiting: bool, shape: &V19FixtureShape) {
    let V19FixtureShape {
        instrument,
        price_scale,
        quantity_scale,
        two_quantity,
        entry,
        ..
    } = *shape;
    let connection = Connection::open(path).expect("fixture database");
    crate::store::create_schema_at(&connection, 19);
    let priced = contract_json(
        &serde_json::json!({"units": 25, "scale": 2}),
        &serde_json::json!({"kind": "fixed", "tick": {"units": 25, "scale": 2}}),
    );
    let unpriced = contract_json(
        &serde_json::Value::Null,
        &serde_json::json!({"kind": "unknown"}),
    );
    let provenance = r#"{"venue_id":"aeris-sim","provider_id":"fixture","session_generation":1,"source_sequence":1,"observed_unix_nanos":1}"#;
    let awaiting_template = template_json("legacy-awaiting", 8, 8);
    let batch = format!(
        "INSERT INTO accounts(id,display_name,environment,currency,currency_scale,venue_id)
         VALUES ('sim','SIM • Legacy','simulated','USD',2,'aeris-sim');
         INSERT INTO instruments(id,price_scale,quantity_scale,contract_json)
         VALUES ('{instrument}',{price_scale},{quantity_scale},'{priced}');
         INSERT INTO orders(id,client_order_id,account_id,instrument_id,side,order_type,
             time_in_force,quantity_units,quantity_scale,filled_units,filled_scale,
             limit_units,limit_scale,status,submitted_unix_nanos,provenance_json)
         VALUES ('ord-awaiting','awaiting-entry','sim','{instrument}','buy','limit','gtc',
                 {two_quantity},{quantity_scale},0,{quantity_scale},{entry},{price_scale},'working',1,'{provenance}');
         INSERT INTO managed_brackets(bracket_id,template_json,entry_client_order_id,
             stop_client_order_id,target_client_order_ids_json,status)
         VALUES ('awaiting-entry','{awaiting_template}','awaiting-entry',NULL,'[]','awaiting_entry');"
    );
    let mut batches = vec![batch];
    if !only_awaiting {
        let nogrid_template = template_json("legacy-nogrid", 4, 4);
        batches.push(format!(
            "INSERT INTO instruments(id,price_scale,quantity_scale,contract_json)
             VALUES ('NOGRID',2,0,'{unpriced}');
             INSERT INTO orders(id,client_order_id,account_id,instrument_id,side,order_type,
                 time_in_force,quantity_units,quantity_scale,filled_units,filled_scale,
                 limit_units,limit_scale,status,submitted_unix_nanos,provenance_json)
             VALUES ('ord-nogrid','nogrid-entry','sim','NOGRID','buy','limit','gtc',
                     1,0,0,0,500,2,'working',1,'{provenance}');
             INSERT INTO managed_brackets(bracket_id,template_json,entry_client_order_id,
                 stop_client_order_id,target_client_order_ids_json,status)
             VALUES ('nogrid-entry','{nogrid_template}','nogrid-entry',NULL,'[]','awaiting_entry');"
        ));
        batches.push(v19_bracket_orders(shape, provenance));
    }
    connection
        .execute_batch(&batches.concat())
        .expect("fixture rows");
}
fn v19_bracket_orders(shape: &V19FixtureShape, provenance: &str) -> String {
    let V19FixtureShape {
        instrument,
        price_scale,
        quantity_scale,
        two_quantity,
        one_quantity,
        entry,
        stop,
        target,
        protect,
    } = *shape;
    let active_template = template_json("legacy-active", 8, 8);
    let done_template = template_json("legacy-done", 8, 8);
    let dead_template = template_json("legacy-dead", 8, 8);
    format!(
            "INSERT INTO orders(id,client_order_id,account_id,instrument_id,side,order_type,
                 time_in_force,quantity_units,quantity_scale,filled_units,filled_scale,
                 limit_units,limit_scale,stop_units,stop_scale,status,submitted_unix_nanos,
                 provenance_json)
             VALUES ('ord-active-entry','active-entry','sim','{instrument}','buy','limit','gtc',
                     {two_quantity},{quantity_scale},{two_quantity},{quantity_scale},{entry},{price_scale},NULL,NULL,'filled',1,'{provenance}'),
                    ('ord-active-stop','active-stop','sim','{instrument}','sell','stop','gtc',
                     {two_quantity},{quantity_scale},0,{quantity_scale},NULL,NULL,{stop},{price_scale},'working',2,'{provenance}'),
                    ('ord-active-target','active-target','sim','{instrument}','sell','limit','gtc',
                     {two_quantity},{quantity_scale},0,{quantity_scale},{target},{price_scale},NULL,NULL,'working',2,'{provenance}'),
                    ('ord-done-entry','done-entry','sim','{instrument}','buy','limit','gtc',
                     {one_quantity},{quantity_scale},{one_quantity},{quantity_scale},{entry},{price_scale},NULL,NULL,'filled',1,'{provenance}'),
                    ('ord-done-stop','done-stop','sim','{instrument}','sell','stop','gtc',
                     {one_quantity},{quantity_scale},{one_quantity},{quantity_scale},NULL,NULL,{stop},{price_scale},'filled',2,'{provenance}'),
                    ('ord-dead-entry','dead-entry','sim','{instrument}','buy','limit','gtc',
                     {one_quantity},{quantity_scale},0,{quantity_scale},{entry},{price_scale},NULL,NULL,'cancelled',1,'{provenance}'),
                    ('ord-protect','protect-client','sim','{instrument}','sell','stop','gtc',
                     {one_quantity},{quantity_scale},0,{quantity_scale},NULL,NULL,{protect},{price_scale},'working',1,'{provenance}');
             INSERT INTO protective_orders(client_order_id,role)
             VALUES ('protect-client','stop_loss');
             INSERT INTO managed_brackets(bracket_id,template_json,entry_client_order_id,
                 stop_client_order_id,target_client_order_ids_json,status,
                 entry_price_units,entry_price_scale)
             VALUES ('active-entry','{active_template}','active-entry','active-stop','[\"active-target\"]','active',
                     {entry},{price_scale});
             INSERT INTO managed_brackets(bracket_id,template_json,entry_client_order_id,
                 stop_client_order_id,target_client_order_ids_json,status)
             VALUES ('done-entry','{done_template}','done-entry','done-stop','[]','completed'),
                    ('dead-entry','{dead_template}','dead-entry',NULL,'[]','cancelled');"
        )
}

/// Writes the VAL-TRD-050/051 desktop fixture: a V19 store with awaiting, active, completed and
/// cancelled managed brackets plus a standalone protective order. The instrument is the live
/// `hyperliquid:perp:BTC` so the desktop default chart shows the migrated legs; the prices sit
/// near the October 2026 BTC range and only affect the chart viewport.
#[test]
#[ignore = "writes the documented V19 fixture path for desktop validation"]
fn generate_v19_bracket_fixture_for_validation() {
    let path = std::env::var_os("AERIS_V19_FIXTURE_OUT")
        .map(std::path::PathBuf::from)
        .expect("set AERIS_V19_FIXTURE_OUT to the output trading.sqlite3 path");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("fixture parent");
    }
    write_v19_priced_fixture(&path, false, &CHART_SHAPE);
    println!("generated V19 bracket fixture at {}", path.display());
}

/// Desktop-validation shape: the live BTC perpetual at its real scale 8, prices near the
/// October 2026 range so the migrated legs land inside the default chart viewport.
const CHART_SHAPE: V19FixtureShape = V19FixtureShape {
    instrument: "hyperliquid:perp:BTC",
    price_scale: 8,
    quantity_scale: 8,
    two_quantity: 20_000_000,
    one_quantity: 10_000_000,
    entry: 8_150_000_000_000,
    stop: 8_120_000_000_000,
    target: 8_210_000_000_000,
    protect: 8_130_000_000_000,
};

/// The pre-migration backup keeps the schema and rows the fixture started with.
fn assert_v19_backup(directory: &TestDirectory) {
    let backups = std::fs::read_dir(directory.0.join("backups"))
        .expect("backup directory")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("trading-v19-") && name.ends_with(".sqlite3"))
        })
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 1, "exactly one V19 backup is written");
    let connection = Connection::open(&backups[0]).expect("backup database");
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("backup version");
    assert_eq!(version, 19, "the backup keeps the pre-migration schema");
    let group_tables: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master
             WHERE name IN ('order_groups','order_group_legs')",
            [],
            |row| row.get(0),
        )
        .expect("backup tables");
    assert_eq!(group_tables, 0, "the backup predates the group tables");
    for (table, expected) in [
        ("orders", 9_i64),
        ("managed_brackets", 5),
        ("protective_orders", 1),
        ("instruments", 2),
        ("accounts", 1),
    ] {
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("backup rows");
        assert_eq!(
            count, expected,
            "the backup keeps the original {table} rows"
        );
    }
}

fn rows(connection: &Connection, sql: &str) -> Vec<(String, String)> {
    connection
        .prepare(sql)
        .expect("query")
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .expect("rows")
        .collect::<Result<Vec<_>, _>>()
        .expect("row values")
}

/// Asserts the converted awaiting bracket's held stop and target in the snapshot, at exactly
/// the prices the legacy planned-leg projection showed (stop 100.00 - 8 x 0.25, target
/// 100.00 + 8 x 0.25), and that the legacy reader views keep serving the desktop.
fn assert_converted_held_legs(snapshot: &TradingSnapshot) {
    let entry_client = ClientOrderId::try_new("awaiting-entry").expect("client id");
    let stop_client = managed_child_client_order_id(&entry_client, "stop", 0).expect("stop id");
    let target_client =
        managed_child_client_order_id(&entry_client, "target", 0).expect("target id");
    let leg = |client: &ClientOrderId| {
        snapshot
            .orders
            .iter()
            .find(|order| order.client_order_id == *client)
            .unwrap_or_else(|| panic!("held leg {client:?} is an order"))
    };
    let stop = leg(&stop_client);
    assert_eq!(
        (
            stop.status,
            stop.side,
            stop.order_type,
            stop.stop_price,
            stop.quantity
        ),
        (
            OrderStatus::Inactive,
            OrderSide::Sell,
            OrderType::Stop,
            FixedPoint::try_new(9_800, 2).ok(),
            FixedPoint::try_new(2, 0).expect("quantity")
        ),
        "the held stop keeps the legacy planned price and full entry quantity"
    );
    let target = leg(&target_client);
    assert_eq!(
        (
            target.status,
            target.side,
            target.order_type,
            target.limit_price,
            target.quantity
        ),
        (
            OrderStatus::Inactive,
            OrderSide::Sell,
            OrderType::Limit,
            FixedPoint::try_new(10_200, 2).ok(),
            FixedPoint::try_new(2, 0).expect("quantity")
        ),
        "the held target keeps the legacy planned price and allocated quantity"
    );
    let mut planned = snapshot
        .planned_legs
        .iter()
        .map(|leg| leg.client_order_id.as_str().to_string())
        .collect::<Vec<_>>();
    planned.sort_unstable();
    let mut expected = [
        stop_client.as_str().to_string(),
        target_client.as_str().to_string(),
    ];
    expected.sort_unstable();
    assert_eq!(planned, expected, "held legs project as planned legs");
    assert_legacy_bracket_views(snapshot);
}
fn assert_legacy_bracket_views(snapshot: &TradingSnapshot) {
    assert!(
        snapshot.managed_brackets.iter().any(|bracket| {
            bracket.bracket_id == "awaiting-entry"
                && bracket.status == BracketViewStatus::AwaitingEntry
        }),
        "the converted bracket keeps its legacy reader view"
    );
    assert!(
        snapshot.managed_brackets.iter().any(|bracket| {
            bracket.bracket_id == "active-entry" && bracket.status == BracketViewStatus::Active
        }),
        "the active legacy bracket stays legacy-owned"
    );
}

/// Asserts the per-row group, legacy-table and leg-offset facts persisted in the migrated
/// database.
fn assert_migrated_rows(path: &std::path::Path) {
    let connection = Connection::open(path).expect("migrated database");
    let mut groups = rows(
        &connection,
        "SELECT group_id,status FROM order_groups ORDER BY group_id",
    );
    groups.sort();
    assert_eq!(
        groups,
        [
            ("active-entry".to_string(), "active".to_string()),
            ("awaiting-entry".to_string(), "pending".to_string()),
            ("dead-entry".to_string(), "cancelled".to_string()),
            ("done-entry".to_string(), "completed".to_string()),
            ("nogrid-entry".to_string(), "cancelled".to_string()),
            ("protection/ord-protect".to_string(), "active".to_string()),
        ],
        "every fixture row becomes exactly one group"
    );
    let legacy_tables = rows(
        &connection,
        "SELECT name FROM sqlite_master WHERE type='table'
         AND name IN ('managed_brackets','protective_orders')",
    );
    assert!(
        legacy_tables.is_empty(),
        "every awaiting row converted, so the V24 drop retired the legacy tables"
    );
    assert_eq!(
        rows(
            &connection,
            "SELECT role,CAST(offset_ticks AS TEXT) FROM order_group_legs
             WHERE group_id='awaiting-entry' ORDER BY role DESC",
        ),
        [
            ("take_profit".to_string(), "8".to_string()),
            ("stop_loss".to_string(), "8".to_string()),
        ],
        "converted legs keep their template offsets"
    );
}

#[test]
fn v19_awaiting_brackets_convert_exactly_at_startup() {
    let directory = TestDirectory::new("v19-bracket-conversion");
    let path = directory.0.join("trading.sqlite3");
    write_v19_bracket_fixture(&path, false);
    let service = start_service(&directory);
    let snapshot = service.snapshot().expect("snapshot");
    assert_converted_held_legs(&snapshot);

    // The unpriceable bracket becomes a cancelled group; its entry keeps working unmanaged.
    // The fixture keeps no position row, so its recovered protection needs no coverage repair.
    assert_eq!(
        snapshot.recovery_notices.len(),
        1,
        "the unpriceable conversion raises one typed notice"
    );
    let notice = &snapshot.recovery_notices[0];
    assert_eq!(notice.kind, RecoveryNoticeKind::UnpriceableBracket);
    assert_eq!(notice.subject, "nogrid-entry");
    assert!(
        notice.detail.contains("could not be priced"),
        "the notice explains the repair"
    );
    let nogrid_entry = snapshot
        .orders
        .iter()
        .find(|order| order.client_order_id.as_str() == "nogrid-entry")
        .expect("unpriceable entry");
    assert_eq!(
        nogrid_entry.status,
        OrderStatus::Working,
        "an unpriceable bracket never changes its entry"
    );
    service.shutdown_for_test("shutdown");

    assert_v19_backup(&directory);
    assert_migrated_rows(&path);

    // Reopening the migrated database changes nothing and raises no further notice: the
    // notice belongs to the start that performed the repair.
    let restarted = start_service(&directory);
    let restart_snapshot = restarted.snapshot().expect("restart snapshot");
    assert_eq!(
        restart_snapshot.recovery_notices,
        [],
        "the notice is raised at the repairing start only"
    );
    assert_eq!(
        restart_snapshot,
        TradingSnapshot {
            recovery_notices: Vec::new(),
            ..snapshot
        },
        "reopening the converted database changes nothing"
    );
    restarted.shutdown_for_test("shutdown");
}

#[test]
fn failed_awaiting_conversion_rolls_back_and_retries_on_next_start() {
    let directory = TestDirectory::new("awaiting-conversion-rollback");
    let path = directory.0.join("trading.sqlite3");
    write_v19_bracket_fixture(&path, true);
    let configuration = config(&directory);
    let mut store = TradingStore::open(&configuration.database_path, configuration.retention)
        .expect("store opens");
    store.crash_during_commit(1);
    let (sender, _receiver) = mpsc::sync_channel(1);
    let opened = TradingCore::open_with_store(
        store,
        configuration.retention,
        Arc::new(ManualClock::new(1_000_000_000_000)),
        configuration.execution,
        Weak::new(),
        Arc::new(MarketFeedInbox::new(
            sender,
            Arc::new(AtomicBool::new(false)),
        )),
    );
    assert!(opened.is_err(), "the injected failure aborts startup");

    let connection = Connection::open(&path).expect("database after failure");
    assert_eq!(
        rows(
            &connection,
            "SELECT bracket_id,status FROM managed_brackets"
        ),
        [("awaiting-entry".to_string(), "awaiting_entry".to_string())],
        "a failed conversion keeps the legacy row"
    );
    assert!(
        rows(&connection, "SELECT group_id,status FROM order_groups").is_empty(),
        "a failed conversion writes no group"
    );
    assert_eq!(
        rows(&connection, "SELECT id,status FROM orders"),
        [("ord-awaiting".to_string(), "working".to_string())],
        "a failed conversion writes no leg order"
    );
    drop(connection);

    let service = start_service(&directory);
    let snapshot = service.snapshot().expect("snapshot after retry");
    assert_eq!(
        snapshot
            .orders
            .iter()
            .filter(|order| order.status == OrderStatus::Inactive)
            .count(),
        2,
        "the retry converts the bracket"
    );
    assert_eq!(snapshot.recovery_notices, []);
    service.shutdown_for_test("shutdown");
}
