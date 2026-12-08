//! Which split of a budget a reservation counts in.

use crate::ids::{AppId, EnvironmentId};
use crate::maps::{Labels, Split};
use crate::model::BudgetDefinition;

/// The split a reservation falls in for a budget: the values of the budget's split labels.
/// `None` when the budget does not count the reservation, because:
///
/// - the budget is for an app and the reservation's key is another app's, or has no app (an
///   app's budget never counts a reservation made with the organization's key);
/// - the budget is for an environment and the reservation was made in another;
/// - the reservation lacks one of the budget's labels, or has another value for it; or
/// - the reservation lacks one of the budget's split labels.
///
/// No label key is special: `__proto__` and `constructor` are keys like any other.
pub fn split_of(
    definition: &BudgetDefinition,
    app: Option<&AppId>,
    environment: &EnvironmentId,
    labels: &Labels,
) -> Option<Split> {
    if definition
        .app
        .as_ref()
        .is_some_and(|wanted| Some(wanted) != app)
    {
        return None;
    }
    if definition
        .environment
        .as_ref()
        .is_some_and(|wanted| wanted != environment)
    {
        return None;
    }
    if !definition
        .labels
        .iter()
        .all(|(key, value)| labels.get(key.as_str()) == Some(value))
    {
        return None;
    }
    Split::of_keys(&definition.split_by, |key| labels.get(key.as_str()))
}
