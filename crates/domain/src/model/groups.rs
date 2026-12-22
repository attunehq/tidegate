//! The groups of a spend report's rows, held together.
//!
//! A report may have a group for each of many thousands of rows. Were each a list of strings, a
//! report would be hundreds of thousands of small allocations, and an allocator keeps the memory
//! of those long after they are freed. Here every group's text is in one string, so a report takes
//! little more memory than its text does, and gives all of it back.

use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::sync::Arc;

use serde::{Serialize, Serializer};

/// A group: its value of each facet a report groups by, or `None` where a reservation has none.
pub type Group = Vec<Option<String>>;

/// Groups, each once, by their places: 0 is the first added.
#[derive(Clone, Debug, Default)]
pub struct Groups {
    /// Every value's text, one after another.
    text: String,
    /// Where in `text` each group's values are, one group after another.
    values: Vec<Option<Range<usize>>>,
    /// Where in `values` each group is.
    groups: Vec<Range<usize>>,
}

impl Groups {
    /// How many there are.
    pub(crate) fn len(&self) -> usize {
        self.groups.len()
    }

    /// The values of the group at `place`: none, if there is no such place.
    pub(crate) fn at(&self, place: usize) -> impl Iterator<Item = Option<&str>> + Clone {
        let values = self
            .groups
            .get(place)
            .and_then(|range| self.values.get(range.clone()))
            .unwrap_or_default();
        values.iter().map(|value| {
            value
                .clone()
                .map(|range| self.text.get(range).unwrap_or_default())
        })
    }

    fn push(&mut self, group: &[Option<String>]) -> usize {
        let first = self.values.len();
        for value in group {
            let start = self.text.len();
            self.values.push(value.as_deref().map(|value| {
                self.text.push_str(value);
                start..self.text.len()
            }));
        }
        self.groups.push(first..self.values.len());
        self.groups.len() - 1
    }
}

/// Groups being added, which finds those already there.
#[derive(Clone, Debug, Default)]
pub(crate) struct GroupsByValue {
    groups: Groups,
    hasher: RandomState,
    /// The last group added with each hash.
    last: HashMap<u64, usize>,
    /// For each group, the one added before it with the same hash.
    before: Vec<Option<usize>>,
}

impl GroupsByValue {
    /// The place of `group`, which is added unless it is there; and whether it was added.
    pub(crate) fn add(&mut self, group: &[Option<String>]) -> (usize, bool) {
        let hash = self.hasher.hash_one(group);
        let mut same_hash = self.last.get(&hash).copied();
        while let Some(place) = same_hash {
            if self.groups.at(place).eq(group.iter().map(Option::as_deref)) {
                return (place, false);
            }
            same_hash = self.before.get(place).copied().flatten();
        }
        let place = self.groups.push(group);
        self.before.push(self.last.insert(hash, place));
        (place, true)
    }

    pub(crate) fn into_groups(self) -> Groups {
        self.groups
    }
}

/// One of [`Groups`], which it shares with the report's other rows.
#[derive(Clone)]
pub struct SpendGroup {
    groups: Arc<Groups>,
    place: usize,
}

impl SpendGroup {
    pub(crate) fn new(groups: &Arc<Groups>, place: usize) -> Self {
        Self {
            groups: Arc::clone(groups),
            place,
        }
    }

    /// Its value of each facet the report groups by, in the query's order.
    pub fn values(&self) -> impl Iterator<Item = Option<&str>> + Clone {
        self.groups.at(self.place)
    }
}

impl From<Group> for SpendGroup {
    fn from(group: Group) -> Self {
        let mut groups = Groups::default();
        let place = groups.push(&group);
        Self::new(&Arc::new(groups), place)
    }
}

impl PartialEq for SpendGroup {
    fn eq(&self, other: &Self) -> bool {
        self.values().eq(other.values())
    }
}

impl Eq for SpendGroup {}

impl fmt::Debug for SpendGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.values()).finish()
    }
}

impl Serialize for SpendGroup {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.values())
    }
}
