use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::binding::Binding;
use crate::devices::{PageGroup, group_of};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Page {
    pub name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<PageGroup>,
    pub bindings: BTreeMap<String, Binding>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

impl Page {
    pub fn new(name: &str, groups: &[PageGroup], bindings: impl IntoIterator<Item = (&'static str, Binding)>) -> Page {
        Page {
            name: name.to_string(),
            groups: groups.to_vec(),
            bindings: bindings.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            auto: false,
        }
    }

    pub fn in_group(&self, group: PageGroup) -> bool {
        self.groups.is_empty() || self.groups.contains(&group)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub base: BTreeMap<String, Binding>,
    pub pages: Vec<Page>,
    pub contexts: BTreeMap<String, Vec<String>>,
}

impl Profile {
    pub fn page(&self, name: &str) -> Option<&Page> {
        self.pages.iter().find(|p| p.name == name)
    }

    pub fn pages_in(&self, group: PageGroup) -> impl Iterator<Item = &Page> {
        self.pages.iter().filter(move |p| p.in_group(group) && !p.auto)
    }

    pub fn step_page(&self, group: PageGroup, current: Option<&str>, step: i32) -> Option<String> {
        let names: Vec<&str> = self.pages_in(group).map(|p| p.name.as_str()).collect();
        if names.is_empty() {
            return None;
        }
        let n = names.len() as i64;
        let i = current.and_then(|c| names.iter().position(|p| *p == c)).map_or(0, |i| i as i64);
        let j = (i + i64::from(step)).rem_euclid(n);
        names.get(usize::try_from(j).unwrap_or(0)).map(|s| s.to_string())
    }

    pub fn binding<'a>(&'a self, control: &str, pages: &BTreeMap<PageGroup, String>) -> Option<&'a Binding> {
        let group = group_of(control);
        pages.get(&group).and_then(|name| self.page(name)).and_then(|p| p.bindings.get(control)).or_else(|| self.base.get(control))
    }

    pub fn pages_for_context(&self, context: &str) -> BTreeMap<PageGroup, String> {
        self.context_pages(context, true)
    }

    pub fn context_pages(&self, context: &str, include_default: bool) -> BTreeMap<PageGroup, String> {
        let mut out = BTreeMap::new();
        for key in crate::context::fallbacks(context) {
            if !include_default && key == "default" {
                break;
            }
            if let Some(names) = self.contexts.get(&key) {
                for name in names {
                    let Some(page) = self.page(name) else { continue };
                    for g in PageGroup::ALL {
                        if page.in_group(g) {
                            out.entry(g).or_insert_with(|| page.name.clone());
                        }
                    }
                }
            }
            if out.len() == PageGroup::ALL.len() {
                break;
            }
        }
        out
    }

    /// Call page `old` `new`, everywhere the profile names it: its contexts and the keys that go there.
    pub fn rename_page(&mut self, old: &str, new: &str) {
        if let Some(p) = self.pages.iter_mut().find(|p| p.name == old) {
            p.name = new.to_string();
        }
        for name in self.contexts.values_mut().flatten().filter(|n| *n == old) {
            *name = new.to_string();
        }
        for b in self.base.values_mut().chain(self.pages.iter_mut().flat_map(|p| p.bindings.values_mut())) {
            if let Binding::Page { page } = b
                && page == old
            {
                *page = new.to_string();
            }
        }
    }

    pub fn sanitize(&mut self) {
        let mut names = UniqueNames::default();
        for (i, p) in self.pages.iter_mut().enumerate() {
            if p.name.trim().is_empty() {
                p.name = format!("Page {}", i + 1);
            }
            p.name = names.claim(&p.name);
        }
        let names: std::collections::BTreeSet<String> = self.pages.iter().map(|p| p.name.clone()).collect();
        for list in self.contexts.values_mut() {
            list.retain(|n| names.contains(n));
        }
        self.contexts.retain(|_, l| !l.is_empty());
    }
}

/// Numbers names that repeat (`Cull`, `Cull 2`, `Cull 3`). For each name it goes on from the last number given, so a
/// file that names thousands of things alike costs one look each.
#[derive(Default)]
pub(crate) struct UniqueNames {
    taken: std::collections::BTreeSet<String>,
    next: BTreeMap<String, usize>,
}

impl UniqueNames {
    /// `base`, or `base` with the lowest free number when it is taken; the result is taken from now on.
    pub(crate) fn claim(&mut self, base: &str) -> String {
        if self.taken.insert(base.to_string()) {
            return base.to_string();
        }
        let n = self.next.entry(base.to_string()).or_insert(2);
        loop {
            let name = format!("{base} {n}");
            *n = n.saturating_add(1);
            if self.taken.insert(name.clone()) {
                return name;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::Binding as B;

    fn profile() -> Profile {
        let mut p = Profile {
            name: "T".into(),
            base: [("pad.1".to_string(), B::command("edit.undo"))].into_iter().collect(),
            pages: vec![
                Page::new("Cull", &[PageGroup::Keys], [("key.1", B::command("library.previous"))]),
                Page::new("Edit", &[PageGroup::Keys], [("key.1", B::command("develop.copy"))]),
                Page::new("Light", &[PageGroup::Dials], [("dial", B::value("light.exposure"))]),
                Page { auto: true, ..Page::new("Crop", &[], [("key.1", B::command("crop.rotateAspect")), ("dial", B::value("crop.angle"))]) },
            ],
            ..Default::default()
        };
        p.contexts.insert("default".into(), vec!["Cull".into(), "Light".into()]);
        p.contexts.insert("crop".into(), vec!["Crop".into()]);
        p
    }

    #[test]
    fn bindings_resolve_by_group_page_then_base() {
        let p = profile();
        let pages: BTreeMap<_, _> = [(PageGroup::Keys, "Edit".to_string()), (PageGroup::Dials, "Light".to_string())].into_iter().collect();
        assert_eq!(p.binding("key.1", &pages), Some(&B::command("develop.copy")));
        assert_eq!(p.binding("dial", &pages), Some(&B::value("light.exposure")));
        assert_eq!(p.binding("pad.1", &pages), Some(&B::command("edit.undo")), "base");
        assert_eq!(p.binding("key.2", &pages), None);
    }

    #[test]
    fn contexts_fall_back_to_parents_and_default() {
        let p = profile();
        let crop = p.pages_for_context("crop");
        assert_eq!(crop.get(&PageGroup::Keys).map(String::as_str), Some("Crop"));
        assert_eq!(crop.get(&PageGroup::Dials).map(String::as_str), Some("Crop"), "a page of both groups fills both");
        let d = p.pages_for_context("develop.light");
        assert_eq!(d.get(&PageGroup::Keys).map(String::as_str), Some("Cull"));
        assert_eq!(d.get(&PageGroup::Dials).map(String::as_str), Some("Light"));
    }

    #[test]
    fn paging_wraps_within_a_group() {
        let p = profile();
        assert_eq!(p.step_page(PageGroup::Keys, Some("Cull"), 1).as_deref(), Some("Edit"));
        assert_eq!(p.step_page(PageGroup::Keys, Some("Edit"), 1).as_deref(), Some("Cull"), "the automatic Crop page is skipped");
        assert_eq!(p.step_page(PageGroup::Keys, Some("Cull"), -1).as_deref(), Some("Edit"));
        assert_eq!(p.step_page(PageGroup::Keys, Some("Crop"), 1).as_deref(), Some("Edit"), "from an automatic page: on from the first");
        assert_eq!(p.step_page(PageGroup::Dials, None, 1).as_deref(), Some("Light"), "one dial page: stays");
        assert_eq!(Profile::default().step_page(PageGroup::Keys, None, 1), None);
    }

    #[test]
    fn sanitize_makes_names_unique_and_drops_dangling_contexts() {
        let mut p = profile();
        p.pages.push(Page { name: "Cull".into(), ..Default::default() });
        p.pages.push(Page::default());
        p.contexts.insert("x".into(), vec!["Missing".into()]);
        p.sanitize();
        let names: Vec<_> = p.pages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Cull", "Edit", "Light", "Crop", "Cull 2", "Page 6"]);
        assert!(!p.contexts.contains_key("x"));
    }

    #[test]
    fn many_pages_of_one_name_are_numbered_without_delay() {
        // a crafted .lp5 names thousands of pages alike; numbering them must not try every number again each time
        let mut p = Profile {
            name: "T".into(),
            pages: (0..6000).map(|_| Page { name: "Page".into(), ..Default::default() }).collect(),
            ..Default::default()
        };
        p.pages.push(Page { name: "Page 2".into(), ..Default::default() });
        let start = std::time::Instant::now();
        p.sanitize();
        assert!(start.elapsed().as_secs_f64() < 2.0, "{:?}", start.elapsed());
        assert_eq!((p.pages[1].name.as_str(), p.pages[5999].name.as_str(), p.pages[6000].name.as_str()), ("Page 2", "Page 6000", "Page 2 2"));
    }
}
