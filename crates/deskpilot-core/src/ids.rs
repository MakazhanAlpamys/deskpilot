//! Stable element ids across observations, and element-list deltas.
//!
//! An element keeps its id while its (role, automation_id, name, n-th
//! occurrence) key stays on screen, so the agent can send `observe(delta)`
//! and receive only what changed instead of the whole list again.

use std::collections::HashMap;

use crate::types::Element;

#[derive(Debug, Default)]
pub struct IdMap {
    next: u32,
    map: HashMap<String, u32>,
}

fn base_key(e: &Element) -> String {
    format!("{}\u{1}{}\u{1}{}", e.role, e.automation_id, e.name)
}

impl IdMap {
    /// Assign stable ids in place.
    pub fn assign(&mut self, elements: &mut [Element]) {
        let mut seen: HashMap<String, u32> = HashMap::new();
        for e in elements.iter_mut() {
            let base = base_key(e);
            let n = seen.entry(base.clone()).or_insert(0);
            let key = format!("{base}\u{1}{n}");
            *n += 1;
            let id = match self.map.get(&key) {
                Some(id) => *id,
                None => {
                    self.next += 1;
                    self.map.insert(key, self.next);
                    self.next
                }
            };
            e.id = id;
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
        m.assign(&mut a);
        assert_eq!(a.iter().map(|e| e.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        // Reordered + one new element: old ids survive.
        let mut b = vec![
            el("Edit", "", None),
            el("Text", "Saved", None),
            el("Button", "OK", None),
        ];
        m.assign(&mut b);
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
        m.assign(&mut a);
        let mut b = vec![
            el("Button", "OK", None),
            el("Edit", "Amount", Some("1140.00")),
            el("Text", "Saved", None),
        ];
        m.assign(&mut b);
        let (changed, removed) = delta(&a, &b);
        let names: Vec<_> = changed.iter().map(|e| (e.id, e.name.as_str())).collect();
        assert_eq!(names, vec![(2, "Amount"), (4, "Saved")]);
        assert_eq!(removed, vec![3]);
        let (c2, r2) = delta(&b, &b);
        assert!(c2.is_empty() && r2.is_empty());
    }
}
