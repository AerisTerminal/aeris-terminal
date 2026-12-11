//! User-managed order templates (ATM strategies): a named default quantity, one stop and up
//! to [`MAXIMUM_BRACKET_TARGETS`] targets, and an optional trailing stop, every distance in
//! the template's one [`DistanceUnit`]: ticks, or a percent of the entry price that becomes
//! whole ticks of that entry when the bracket is placed. The trading
//! owner keeps at most [`MAXIMUM_ORDER_TEMPLATES`] of them apart from its internal bracket
//! templates, publishes them in the working set and places one through the same bracket path
//! as every other bracket. Removing a template never touches the order groups placed with it:
//! a group keeps its own legs and allocations.

use crate::FixedPoint;
use crate::strategy::{
    BracketStrategyTemplate, BracketTarget, MAXIMUM_BRACKET_TARGETS, TrailingStopRule,
};
use std::fmt;
use std::num::NonZeroU64;

/// At most this many order templates exist; saving another is refused, never evicting one.
pub const MAXIMUM_ORDER_TEMPLATES: usize = 64;
pub const MAXIMUM_ORDER_TEMPLATE_NAME_CHARS: usize = 64;
/// The largest default quantity, in whole order increments (contracts for a future).
pub const MAXIMUM_ORDER_TEMPLATE_QUANTITY: u32 = 1_000;
/// The largest stop, target or trailing distance, in ticks.
pub const MAXIMUM_ORDER_TEMPLATE_TICKS: u32 = 10_000;
/// Every order template identity starts with this prefix, which internal bracket templates
/// never use.
pub const ORDER_TEMPLATE_ID_PREFIX: &str = "user-";
const MAXIMUM_ORDER_TEMPLATE_NAME_BYTES: usize = 128;

/// The identity of the order template numbered `key`.
#[must_use]
pub fn order_template_id(key: NonZeroU64) -> String {
    format!("{ORDER_TEMPLATE_ID_PREFIX}{key:x}")
}

/// The number of an order template identity in its canonical form, or `None` for any other
/// text.
#[must_use]
pub fn order_template_key(template_id: &str) -> Option<NonZeroU64> {
    let digits = template_id.strip_prefix(ORDER_TEMPLATE_ID_PREFIX)?;
    let canonical = !digits.is_empty()
        && digits.len() <= 16
        && !digits.starts_with('0')
        && digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    canonical
        .then(|| u64::from_str_radix(digits, 16).ok())
        .flatten()
        .and_then(NonZeroU64::new)
}

/// The largest percent distance, in hundredths of a percent (50.00%).
pub const MAXIMUM_PERCENT_DISTANCE: u32 = 5_000;
/// Hundredths of a percent in one whole percent.
pub const PERCENT_DISTANCE_SCALE: u32 = 100;

/// How a bracket distance is measured from its entry.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DistanceUnit {
    /// Whole ticks of the instrument's price grid.
    #[default]
    Ticks,
    /// Hundredths of a percent of the entry price (`25` is 0.25%).
    Percent,
}

impl DistanceUnit {
    /// The largest distance of this unit.
    #[must_use]
    pub const fn maximum(self) -> u32 {
        match self {
            Self::Ticks => MAXIMUM_ORDER_TEMPLATE_TICKS,
            Self::Percent => MAXIMUM_PERCENT_DISTANCE,
        }
    }

    const fn accepts(self, distance: u32) -> bool {
        distance >= 1 && distance <= self.maximum()
    }

    /// `distance` of this unit in whole ticks from `reference_units`, the entry price, on a
    /// grid of `tick_units` there (both in the instrument's price units): a percent is rounded
    /// to the nearest tick and is never less than one. `None` when it lands beyond
    /// [`MAXIMUM_ORDER_TEMPLATE_TICKS`] or the price or tick is not positive. Every bracket and
    /// ticket distance in percent becomes ticks through this one conversion.
    #[must_use]
    pub fn ticks(self, distance: u32, reference_units: i64, tick_units: i64) -> Option<u32> {
        match self {
            Self::Ticks => Some(distance),
            Self::Percent => {
                let denominator = i128::from(tick_units) * i128::from(PERCENT_DISTANCE_SCALE) * 100;
                if tick_units <= 0 || reference_units <= 0 {
                    return None;
                }
                let numerator = i128::from(reference_units) * i128::from(distance);
                let ticks = ((numerator + denominator / 2) / denominator).max(1);
                u32::try_from(ticks)
                    .ok()
                    .filter(|ticks| *ticks <= MAXIMUM_ORDER_TEMPLATE_TICKS)
            }
        }
    }
}

/// One profit target: its distance from the entry, in the template's [`DistanceUnit`], and how
/// many of the template's order increments it takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderTemplateTarget {
    pub offset: u32,
    pub quantity: u32,
}

/// A template's trailing stop, in the template's [`DistanceUnit`]: how far price moves in
/// favor before the stop trails, and how far behind it trails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OrderTemplateTrailing {
    pub activation: u32,
    pub distance: u32,
}

/// One user-managed order template.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderTemplate {
    pub template_id: String,
    pub revision: u32,
    pub name: String,
    /// The default order quantity in whole order increments; the targets split exactly this
    /// many.
    pub quantity: u32,
    /// The unit of the stop, target and trailing distances.
    pub distance_unit: DistanceUnit,
    pub stop_offset: u32,
    /// Nearest first.
    pub targets: Vec<OrderTemplateTarget>,
    pub trailing_stop: Option<OrderTemplateTrailing>,
}

/// The part of an order template validation refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OrderTemplateInvalid {
    Identity,
    Revision,
    Name,
    Quantity,
    StopOffset,
    /// No target, or more than [`MAXIMUM_BRACKET_TARGETS`].
    TargetCount,
    /// A target distance of zero ticks or beyond [`MAXIMUM_ORDER_TEMPLATE_TICKS`].
    TargetOffset,
    /// Targets that are not each further than the one before.
    TargetOrder,
    /// A target that takes no quantity.
    TargetQuantity,
    /// Target quantities that do not add up to the template's quantity.
    TargetTotal,
    /// A split the owner cannot reproduce exactly in whole percent allocations.
    TargetSplit,
    TrailingStop,
}

/// A refused order template command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OrderTemplateError {
    Invalid(OrderTemplateInvalid),
    TooManyTemplates,
    UnknownTemplate,
    RevisionMustAdvance {
        current: u32,
    },
    /// The trading owner, its queue or its store failed.
    Owner(String),
}

impl fmt::Display for OrderTemplateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(invalid) => write!(formatter, "order template is invalid: {invalid:?}"),
            Self::TooManyTemplates => write!(
                formatter,
                "at most {MAXIMUM_ORDER_TEMPLATES} order templates are allowed"
            ),
            Self::UnknownTemplate => formatter.write_str("order template is not saved"),
            Self::RevisionMustAdvance { current } => {
                write!(
                    formatter,
                    "order template revision must advance past {current}"
                )
            }
            Self::Owner(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for OrderTemplateError {}

impl From<OrderTemplateInvalid> for OrderTemplateError {
    fn from(invalid: OrderTemplateInvalid) -> Self {
        Self::Invalid(invalid)
    }
}

impl OrderTemplate {
    /// Checks every field the owner would refuse, in the order the editor shows them.
    ///
    /// # Errors
    /// Returns the first refused part.
    pub fn validate(&self) -> Result<(), OrderTemplateInvalid> {
        if order_template_key(&self.template_id).is_none() {
            return Err(OrderTemplateInvalid::Identity);
        }
        if self.revision == 0 {
            return Err(OrderTemplateInvalid::Revision);
        }
        let name = self.name.trim();
        if name.is_empty()
            || name.len() != self.name.len()
            || self.name.chars().count() > MAXIMUM_ORDER_TEMPLATE_NAME_CHARS
            || self.name.len() > MAXIMUM_ORDER_TEMPLATE_NAME_BYTES
            || self.name.chars().any(char::is_control)
        {
            return Err(OrderTemplateInvalid::Name);
        }
        if !(1..=MAXIMUM_ORDER_TEMPLATE_QUANTITY).contains(&self.quantity) {
            return Err(OrderTemplateInvalid::Quantity);
        }
        let unit = self.distance_unit;
        if !unit.accepts(self.stop_offset) {
            return Err(OrderTemplateInvalid::StopOffset);
        }
        if self.targets.is_empty() || self.targets.len() > MAXIMUM_BRACKET_TARGETS {
            return Err(OrderTemplateInvalid::TargetCount);
        }
        let mut previous_offset = 0;
        let mut total = 0_u32;
        for target in &self.targets {
            if !unit.accepts(target.offset) {
                return Err(OrderTemplateInvalid::TargetOffset);
            }
            if target.offset <= previous_offset {
                return Err(OrderTemplateInvalid::TargetOrder);
            }
            if target.quantity == 0 {
                return Err(OrderTemplateInvalid::TargetQuantity);
            }
            previous_offset = target.offset;
            total = total.saturating_add(target.quantity);
        }
        if total != self.quantity {
            return Err(OrderTemplateInvalid::TargetTotal);
        }
        if let Some(trailing) = self.trailing_stop
            && !(unit.accepts(trailing.activation) && unit.accepts(trailing.distance))
        {
            return Err(OrderTemplateInvalid::TrailingStop);
        }
        self.target_percents().map(|_| ())
    }

    /// The bracket the owner places for this template on an entry at `reference` (its price,
    /// or the touch it fills at), with the instrument's tick of `tick_units` there. Percent
    /// distances become whole ticks of that entry. Each target's share is a whole percent of
    /// the order quantity, chosen so an order of the template's own quantity splits into
    /// exactly the template's target quantities.
    ///
    /// # Errors
    /// Returns the first refused part of the template, or the distance that has no whole
    /// tick count on this entry.
    pub fn bracket_template(
        &self,
        reference: FixedPoint,
        tick_units: i64,
    ) -> Result<BracketStrategyTemplate, OrderTemplateInvalid> {
        self.validate()?;
        let ticks = |distance: u32, refused: OrderTemplateInvalid| {
            self.distance_unit
                .ticks(distance, reference.units(), tick_units)
                .ok_or(refused)
        };
        let targets = self
            .targets
            .iter()
            .zip(self.target_percents()?)
            .map(|(target, quantity_percent)| {
                Ok(BracketTarget {
                    offset_ticks: ticks(target.offset, OrderTemplateInvalid::TargetOffset)?,
                    quantity_percent,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Rounding can bring two nearby percent targets onto the same tick.
        if targets
            .windows(2)
            .any(|pair| pair[1].offset_ticks <= pair[0].offset_ticks)
        {
            return Err(OrderTemplateInvalid::TargetOrder);
        }
        let trailing_stop = self
            .trailing_stop
            .map(|trailing| {
                Ok(TrailingStopRule {
                    activation_ticks: ticks(
                        trailing.activation,
                        OrderTemplateInvalid::TrailingStop,
                    )?,
                    distance_ticks: ticks(trailing.distance, OrderTemplateInvalid::TrailingStop)?,
                })
            })
            .transpose()?;
        Ok(BracketStrategyTemplate {
            template_id: self.template_id.clone(),
            revision: self.revision,
            name: self.name.clone(),
            stop_offset_ticks: ticks(self.stop_offset, OrderTemplateInvalid::StopOffset)?,
            targets,
            trailing_stop,
            break_even: None,
            enabled: true,
        })
    }

    /// The owner floors each target's percent share of the order's increments and gives the
    /// furthest target the rest, so every nearer target takes the smallest percent whose
    /// floor is its quantity and the furthest takes what remains.
    fn target_percents(&self) -> Result<Vec<u8>, OrderTemplateInvalid> {
        let quantity = u64::from(self.quantity);
        let (furthest, nearer) = self
            .targets
            .split_last()
            .ok_or(OrderTemplateInvalid::TargetCount)?;
        let mut percents = Vec::with_capacity(self.targets.len());
        let mut allocated = 0_u64;
        let mut allocated_quantity = 0_u64;
        for target in nearer {
            let wanted = u64::from(target.quantity);
            let percent = (wanted * 100).div_ceil(quantity);
            if quantity * percent / 100 != wanted {
                return Err(OrderTemplateInvalid::TargetSplit);
            }
            allocated += percent;
            allocated_quantity += wanted;
            percents.push(u8::try_from(percent).map_err(|_| OrderTemplateInvalid::TargetSplit)?);
        }
        let last = 100_u64
            .checked_sub(allocated)
            .filter(|percent| *percent > 0)
            .ok_or(OrderTemplateInvalid::TargetSplit)?;
        if quantity.checked_sub(allocated_quantity) != Some(u64::from(furthest.quantity)) {
            return Err(OrderTemplateInvalid::TargetSplit);
        }
        percents.push(u8::try_from(last).map_err(|_| OrderTemplateInvalid::TargetSplit)?);
        Ok(percents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::allocated_target_quantities;

    fn key(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("non-zero key")
    }

    fn template(quantity: u32, targets: &[(u32, u32)]) -> OrderTemplate {
        OrderTemplate {
            template_id: order_template_id(key(0x2a)),
            revision: 1,
            name: "Scalp".to_string(),
            quantity,
            distance_unit: DistanceUnit::Ticks,
            stop_offset: 8,
            targets: targets
                .iter()
                .map(|&(offset, quantity)| OrderTemplateTarget { offset, quantity })
                .collect(),
            trailing_stop: None,
        }
    }

    /// An entry at 20,000.00 on a 0.25 grid (two decimals).
    fn entry() -> FixedPoint {
        FixedPoint::try_new(2_000_000, 2).expect("entry")
    }

    const QUARTER: i64 = 25;

    #[test]
    fn percent_distances_become_the_nearest_whole_tick_of_the_entry() {
        let unit = DistanceUnit::Percent;
        let entry = entry().units();
        // 0.50% of 20,000.00 is 100.00 points: 400 quarter ticks.
        assert_eq!(unit.ticks(50, entry, QUARTER), Some(400));
        // 0.01% is 2.00 points: 8 ticks.
        assert_eq!(unit.ticks(1, entry, QUARTER), Some(8));
        // 0.01% of 10.00 is 0.001, below one 0.25 tick: never less than one tick.
        assert_eq!(unit.ticks(1, 1_000, QUARTER), Some(1));
        // 0.03% of 1,000.00 is 0.30: rounds to one 0.25 tick; 0.04% (0.40) to two.
        assert_eq!(unit.ticks(3, 100_000, QUARTER), Some(1));
        assert_eq!(unit.ticks(4, 100_000, QUARTER), Some(2));
        assert_eq!(unit.ticks(50, entry, 0), None);
        // 50.00% of 500,000.00 is 1,000,000 ticks, beyond the tick bound.
        assert_eq!(unit.ticks(5_000, 50_000_000, QUARTER), None);
        // Ticks pass through unchanged.
        assert_eq!(DistanceUnit::Ticks.ticks(12, entry, QUARTER), Some(12));
    }

    #[test]
    fn a_percent_template_places_its_bracket_in_ticks_of_the_entry() {
        let mut percent = template(3, &[(25, 1), (50, 2)]);
        percent.distance_unit = DistanceUnit::Percent;
        percent.stop_offset = 20;
        percent.trailing_stop = Some(OrderTemplateTrailing {
            activation: 10,
            distance: 5,
        });
        let bracket = percent.bracket_template(entry(), QUARTER).expect("bracket");
        assert_eq!(bracket.stop_offset_ticks, 160);
        assert_eq!(
            bracket
                .targets
                .iter()
                .map(|target| target.offset_ticks)
                .collect::<Vec<_>>(),
            vec![200, 400]
        );
        assert_eq!(
            bracket.trailing_stop,
            Some(TrailingStopRule {
                activation_ticks: 80,
                distance_ticks: 40,
            })
        );
        // Beyond 50.00% is refused, and two targets that round onto one tick are out of order.
        percent.stop_offset = MAXIMUM_PERCENT_DISTANCE + 1;
        assert_eq!(percent.validate(), Err(OrderTemplateInvalid::StopOffset));
        percent.stop_offset = 20;
        percent.targets = vec![
            OrderTemplateTarget {
                offset: 3,
                quantity: 1,
            },
            OrderTemplateTarget {
                offset: 4,
                quantity: 2,
            },
        ];
        percent.trailing_stop = None;
        let coarse = FixedPoint::try_new(10_000, 2).expect("coarse");
        assert_eq!(
            percent.bracket_template(coarse, QUARTER),
            Err(OrderTemplateInvalid::TargetOrder)
        );
    }

    #[test]
    fn identities_round_trip_only_in_canonical_form() {
        assert_eq!(order_template_id(key(0x2a)), "user-2a");
        assert_eq!(order_template_key("user-2a"), Some(key(0x2a)));
        assert_eq!(
            order_template_key(&order_template_id(key(u64::MAX))),
            Some(key(u64::MAX))
        );
        for rejected in [
            "user-",
            "user-0",
            "user-02a",
            "user-2A",
            "user-12345678901234567",
            "managed-bracket",
            " user-2a",
        ] {
            assert_eq!(order_template_key(rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn the_owner_split_of_the_template_quantity_is_exact() {
        for (quantity, targets) in [
            (1, vec![(8, 1)]),
            (3, vec![(4, 1), (8, 1), (12, 1)]),
            (4, vec![(4, 1), (8, 1), (12, 1), (16, 1)]),
            (7, vec![(4, 1), (8, 1), (12, 1), (16, 4)]),
            (99, vec![(4, 1), (8, 1), (12, 1), (16, 96)]),
            (100, vec![(4, 33), (8, 33), (12, 33), (16, 1)]),
            (1_000, vec![(4, 500), (8, 500)]),
        ] {
            let template = template(quantity, &targets);
            let bracket = template
                .bracket_template(entry(), QUARTER)
                .expect("representable split");
            assert!(bracket.validate().is_ok());
            let split = allocated_target_quantities(
                FixedPoint::try_new(i64::from(quantity), 0).expect("quantity"),
                &bracket.targets,
                1,
            )
            .expect("allocation");
            let expected = targets
                .iter()
                .enumerate()
                .map(|(index, &(_, quantity))| {
                    (
                        index,
                        FixedPoint::try_new(i64::from(quantity), 0).expect("quantity"),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(split, expected, "{targets:?}");
        }
    }

    #[test]
    fn invalid_templates_name_the_refused_part() {
        type Case = (fn(&mut OrderTemplate), OrderTemplateInvalid);
        let valid = template(3, &[(4, 1), (8, 2)]);
        assert_eq!(valid.validate(), Ok(()));
        let cases: [Case; 12] = [
            (
                |t| t.template_id = "scalp".into(),
                OrderTemplateInvalid::Identity,
            ),
            (|t| t.revision = 0, OrderTemplateInvalid::Revision),
            (|t| t.name = "  ".into(), OrderTemplateInvalid::Name),
            (|t| t.name = " Scalp".into(), OrderTemplateInvalid::Name),
            (|t| t.name = "x".repeat(65), OrderTemplateInvalid::Name),
            (|t| t.quantity = 0, OrderTemplateInvalid::Quantity),
            (|t| t.stop_offset = 0, OrderTemplateInvalid::StopOffset),
            (|t| t.targets.clear(), OrderTemplateInvalid::TargetCount),
            (
                |t| t.targets[1].offset = 4,
                OrderTemplateInvalid::TargetOrder,
            ),
            (
                |t| t.targets[0].quantity = 0,
                OrderTemplateInvalid::TargetQuantity,
            ),
            (|t| t.quantity = 4, OrderTemplateInvalid::TargetTotal),
            (
                |t| {
                    t.trailing_stop = Some(OrderTemplateTrailing {
                        activation: 4,
                        distance: 0,
                    });
                },
                OrderTemplateInvalid::TrailingStop,
            ),
        ];
        for (change, expected) in cases {
            let mut refused = valid.clone();
            change(&mut refused);
            assert_eq!(refused.validate(), Err(expected));
        }
        let mut far = valid.clone();
        far.targets[1].offset = MAXIMUM_ORDER_TEMPLATE_TICKS + 1;
        assert_eq!(far.validate(), Err(OrderTemplateInvalid::TargetOffset));
        // 32, 32 and 33 of 98: the nearer shares need 33 + 33 + 34 percent, leaving none.
        assert_eq!(
            template(98, &[(4, 32), (8, 32), (12, 33), (16, 1)]).validate(),
            Err(OrderTemplateInvalid::TargetSplit)
        );
    }
}
