//! Stable element ids across observations, and element-list deltas.
//!
//! Preserve an ID while the same native runtime identity is observed.
//! Providers that omit it get fresh IDs so a lookalike cannot inherit a reference.

use std::collections::HashMap;

use crate::types::Element;

#[derive(Debug, Default)]
pub struct IdMap {
    next: u32,
    map: HashMap<Vec<i32>, u32>,
}

impl IdMap {
    /// Forget all element keys but keep the counter, so ids handed out before
    /// (e.g. for another window) are never reused for a different element.
    pub fn forget(&mut self) {
        self.map.clear();
    }

    pub fn assign(
        &mut self,
        elements: &mut [Element],
        mut runtime_ids: impl Iterator<Item = Option<Vec<i32>>>,
    ) {
        let mut previous = std::mem::take(&mut self.map);
        for element in elements {
            let key = runtime_ids.next().flatten().filter(|key| !key.is_empty());
            let id = key
                .as_ref()
                .and_then(|key| previous.remove(key))
                .unwrap_or_else(|| {
                    self.next += 1;
                    self.next
                });
            if let Some(key) = key {
                self.map.insert(key, id);
            }
            element.id = id;
        }
    }
}

fn moved(a: &[i32; 4], b: &[i32; 4]) -> bool {
    a.iter().zip(b).any(|(x, y)| (x - y).abs() > 3)
}

/// Elements that are new or changed (value, enabled, position, name) in `cur`,
/// and ids that disappeared since `prev`.
pub fn delta(prev: &[Element], cur: &[Element]) -> (Vec<Element>, Vec<u32>) {
    let old: HashMap<u32, &Element> = prev.iter().map(|e| (e.id, e)).collect();
    let now: std::collections::HashSet<u32> = cur.iter().map(|e| e.id).collect();
    let changed = cur
        .iter()
        .filter(|e| match old.get(&e.id) {
            None => true,
            Some(o) => {
                o.value != e.value
                    || o.enabled != e.enabled
                    || o.name != e.name
                    || o.role != e.role
                    || o.is_password != e.is_password
                    || moved(&o.rect, &e.rect)
            }
        })
        .cloned()
        .collect();
    let mut removed: Vec<u32> = prev
        .iter()
        .map(|e| e.id)
        .filter(|id| !now.contains(id))
        .collect();
    removed.sort_unstable();
    (changed, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_replacement_gets_a_new_id() {
        let mut map = IdMap::default();
        let mut old = [el("Button", "Record", None)];
        let mut replacement = [el("Button", "Record", None)];
        map.assign(&mut old, runtime([1]));
        map.assign(&mut replacement, runtime([2]));
        assert_ne!(old[0].id, replacement[0].id);
        let old_id = replacement[0].id;
        map.assign(&mut replacement, runtime([2]));
        assert_eq!(old_id, replacement[0].id);
        map.assign(&mut replacement, [None].into_iter());
        assert_ne!(old_id, replacement[0].id);
    }

    fn runtime<const N: usize>(ids: [i32; N]) -> impl Iterator<Item = Option<Vec<i32>>> {
        ids.into_iter().map(|id| Some(vec![42, id]))
    }

    fn el(role: &str, name: &str, value: Option<&str>) -> Element {
        Element {
            id: 0,
            name: name.into(),
            role: role.into(),
            value: value.map(Into::into),
            automation_id: String::new(),
            rect: [0, 0, 10, 10],
            enabled: true,
            is_password: false,
        }
    }

    #[test]
    fn ids_are_stable_and_duplicates_distinct() {
        let mut m = IdMap::default();
        let mut a = vec![
            el("Button", "OK", None),
            el("Edit", "", None),
            el("Edit", "", None),
        ];
        m.assign(&mut a, runtime([1, 2, 3]));
        assert_eq!(a.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        // Reordered + one new element: old ids survive.
        let mut b = vec![
            el("Edit", "", None),
            el("Text", "Saved", None),
            el("Button", "OK", None),
        ];
        m.assign(&mut b, runtime([2, 4, 1]));
        assert_eq!(b.iter().map(|e| e.id).collect::<Vec<_>>(), vec![2, 4, 1]);
    }

    #[test]
    fn delta_reports_changes_only() {
        let mut m = IdMap::default();
        let mut a = vec![
            el("Button", "OK", None),
            el("Edit", "Amount", Some("")),
            el("Text", "Draft", None),
        ];
        m.assign(&mut a, runtime([1, 2, 3]));
        let mut b = vec![
            el("Button", "OK", None),
            el("Edit", "Amount", Some("1140.00")),
            el("Text", "Saved", None),
        ];
        m.assign(&mut b, runtime([1, 2, 4]));
        let (changed, removed) = delta(&a, &b);
        let names: Vec<_> = changed.iter().map(|e| (e.id, e.name.as_str())).collect();
        assert_eq!(names, vec![(2, "Amount"), (4, "Saved")]);
        assert_eq!(removed, vec![3]);
        let (c2, r2) = delta(&b, &b);
        assert!(c2.is_empty() && r2.is_empty());
    }
}
