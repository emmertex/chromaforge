//! Organizing commands: stacks (group, ungroup, set top, expand/collapse, auto-stack by capture
//! time) and virtual copies.

use lcc_catalog::{HistoryStep, Op, PhotoId, Stack, StackId, StackTop};
use serde_json::{Value, json};
use std::collections::HashMap;

use super::{CommandSpec, always, bad, bool_or, cmd, f64_or, has_selection, str_param};
use crate::{Result, Selection, Session};

#[cfg(test)]
thread_local! {
    /// Photos and stacks the stack checks have looked at, so a test can count their work (#175).
    pub(crate) static STACK_WORK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts `n` units of stack-check work in tests; nothing outside them.
#[inline]
fn work(n: usize) {
    #[cfg(test)]
    STACK_WORK.with(|w| w.set(w.get().saturating_add(n as u64)));
    let _ = n;
}

/// Stacks containing any of `targets`, in first-seen order.
fn stacks_of(s: &Session, targets: &[PhotoId]) -> Vec<StackId> {
    let mut seen = std::collections::HashSet::new();
    targets
        .iter()
        .filter_map(|t| {
            work(1);
            s.catalog.stack_of(*t)
        })
        .map(|st| st.id)
        .filter(|id| seen.insert(*id))
        .collect()
}

/// Enabled when any selected photo is stacked. Runs every frame for the menus, so it stops at the
/// first stacked photo (each lookup is an index hit, issue #160).
fn in_stack(s: &Session) -> std::result::Result<(), String> {
    has_selection(s)?;
    if s.selected().iter().any(|p| {
        work(1);
        s.catalog.stack_of(*p).is_some()
    }) {
        Ok(())
    } else {
        Err("no stacked photo selected".into())
    }
}

fn has_stacks(s: &Session) -> std::result::Result<(), String> {
    if s.catalog.stacks().next().is_none() { Err("no stacks".into()) } else { Ok(()) }
}

fn commit_ops(s: &mut Session, label: &str, ops: Vec<Op>) -> Result<usize> {
    let n = ops.len();
    if n > 0 {
        s.commit(label, Op::Batch { ops })?;
    }
    Ok(n)
}

/// After collapsing, keep the active photo visible (move it to its stack's top).
fn fix_active(s: &mut Session) {
    let vis = s.visible_cloned();
    if let Some(a) = s.selection.active
        && !vis.contains(&a)
        && let Some(st) = s.catalog.stack_of(a)
        && let Some(top) = vis.iter().copied().find(|p| st.photos.contains(p)).or_else(|| st.top())
    {
        s.selection = Selection::single(top);
    }
}

fn set_collapsed(s: &mut Session, stacks: Vec<StackId>, collapsed: bool, label: &str) -> Result<Value> {
    let ops = s.catalog.set_collapsed_ops(&stacks, collapsed);
    let n = commit_ops(s, label, ops)?;
    if collapsed {
        fix_active(s);
    }
    Ok(json!({"changed": n}))
}

/// "Copy 3" → 3.
fn copy_number(name: Option<&str>) -> u32 {
    name.and_then(|n| n.strip_prefix("Copy ")).and_then(|n| n.trim().parse().ok()).unwrap_or(0)
}

/// Resolve every requested name before creating copies, so an exhausted counter can't leave a partly completed batch.
/// Explicit names don't depend on the numeric sequence.
fn virtual_copy_names(s: &Session, targets: &[PhotoId], name: Option<&str>) -> Result<Vec<Option<String>>> {
    if let Some(name) = name {
        return Ok(targets.iter().map(|id| s.catalog.photo(*id).map(|_| name.to_string())).collect());
    }

    let mut last_by_master = HashMap::new();
    for id in targets {
        if let Some(photo) = s.catalog.photo(*id) {
            last_by_master.entry(photo.copy_of.unwrap_or(*id)).or_insert(0_u32);
        }
    }
    for photo in s.catalog.photos() {
        if let Some(master) = photo.copy_of
            && let Some(last) = last_by_master.get_mut(&master)
        {
            *last = (*last).max(copy_number(photo.copy_name.as_deref()));
        }
    }

    targets
        .iter()
        .map(|id| {
            let Some(photo) = s.catalog.photo(*id) else { return Ok(None) };
            let master = photo.copy_of.unwrap_or(*id);
            let last = last_by_master.get_mut(&master).ok_or_else(|| bad("photo.virtualCopy", "could not resolve the virtual-copy master"))?;
            let number = last.checked_add(1).ok_or_else(|| {
                bad("photo.virtualCopy", format!("default virtual-copy numbering is exhausted for master {}; provide an explicit name", master.0))
            })?;
            *last = number;
            Ok(Some(format!("Copy {number}")))
        })
        .collect()
}

/// One virtual copy of `src`, named `name` or the next "Copy N" of its master, as `photo.virtualCopy` names them; the
/// selection is left alone. For plug-ins.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn virtual_copy_one(s: &mut Session, src: PhotoId, name: Option<&str>) -> Result<Option<PhotoId>> {
    let Some(Some(name)) = virtual_copy_names(s, &[src], name)?.into_iter().next() else { return Ok(None) };
    virtual_copy(s, src, &name)
}

/// Create one virtual copy of `src`: a new photo sharing its file, with the same settings and metadata, in the same
/// albums and stacked right after it (the stack is expanded so the copy is visible). `name` is resolved by the command
/// before any copies are created.
pub(crate) fn virtual_copy(s: &mut Session, src: PhotoId, name: &str) -> Result<Option<PhotoId>> {
    let Some(orig) = s.catalog.photo(src).cloned() else { return Ok(None) };
    let master = orig.copy_of.unwrap_or(src);
    let id = s.catalog.alloc_photo_id();
    let mut c = (*orig).clone();
    c.id = id;
    c.copy_of = Some(master);
    c.copy_name = Some(name.to_string());
    c.versions.clear();
    c.history = vec![HistoryStep { label: "Virtual Copy".into(), settings: c.develop.clone(), batch: None }];
    c.deleted = false;
    // the baseline describes the master's file; a copy has none of its own
    c.embedded = None;
    let mut ops = vec![Op::AddPhoto { photo: Box::new(c) }];
    for a in s.catalog.albums().filter(|a| !a.is_smart() && a.photos.contains(&src)) {
        let mut photos = a.photos.clone();
        let at = photos.iter().position(|p| *p == src).map_or(photos.len(), |i| i + 1);
        photos.insert(at, id);
        ops.push(Op::SetAlbumPhotos { id: a.id, photos });
    }
    match s.catalog.stack_of(src).cloned() {
        Some(st) => {
            let mut photos = st.photos.clone();
            let at = st.position(src).map_or(photos.len(), |i| i + 1);
            photos.insert(at, id);
            ops.push(Op::SetStack { id: st.id, photos, collapsed: false });
        }
        None => {
            let sid = s.catalog.alloc_stack_id();
            ops.push(Op::AddStack { stack: Stack { id: sid, photos: vec![src, id], collapsed: false } });
        }
    }
    s.commit("Create Virtual Copy", Op::Batch { ops })?;
    Ok(Some(id))
}

/// The active photo when it is a virtual copy whose master is in the catalog (and is itself a
/// master: a chain or a self-reference, from a damaged catalog, is refused rather than followed).
fn copy_and_master(s: &Session, id: PhotoId) -> std::result::Result<PhotoId, String> {
    let copy = s.catalog.photo(id).ok_or("no photo selected")?;
    let master = copy.copy_of.ok_or("not a virtual copy")?;
    if master == id {
        return Err("the virtual copy points at itself".into());
    }
    let m = s.catalog.photo(master).ok_or("the master of this virtual copy is missing")?;
    if m.copy_of.is_some() {
        return Err("the master of this virtual copy is itself a virtual copy".into());
    }
    Ok(master)
}

fn is_virtual_copy(s: &Session) -> std::result::Result<(), String> {
    let id = s.active().ok_or("no photo selected")?;
    copy_and_master(s, id).map(|_| ())
}

/// Swap what the master and the virtual copy `copy` hold as their own: develop settings, History, Before state,
/// metadata, rating, flag and colour label. The master keeps its place (file, sidecar, stack, albums, versions) and the
/// other copies stay its copies; the former original now carries the copy's edit and the copy the original's.
fn set_copy_as_original(s: &mut Session, copy: PhotoId) -> Result<PhotoId> {
    let master = copy_and_master(s, copy).map_err(|e| bad("photo.setCopyAsOriginal", e))?;
    let (Some(m), Some(c)) = (s.catalog.photo(master).cloned(), s.catalog.photo(copy).cloned()) else {
        return Err(bad("photo.setCopyAsOriginal", "the master of this virtual copy is missing"));
    };
    let mut ops = Vec::new();
    for (to, from) in [(&m, &c), (&c, &m)] {
        let id = to.id;
        ops.push(Op::SetDevelop { id, settings: from.develop.clone(), label: "Set Copy as Original".into(), edited: from.edited.clone() });
        ops.push(Op::SetHistory { id, history: from.history.clone() });
        ops.push(Op::SetHistoryCursor { id, cursor: from.history_cursor });
        ops.push(Op::SetBefore { id, before: from.before.clone() });
        ops.push(Op::SetMeta { id, meta: Box::new(from.meta.clone()) });
        ops.push(Op::SetRating { id, rating: from.rating });
        ops.push(Op::SetFlag { id, flag: from.flag });
        ops.push(Op::SetLabel { id, label: from.label });
    }
    s.commit("Set Copy as Original", Op::Batch { ops })?;
    Ok(master)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.setCopyAsOriginal",
            "Set Copy as Original",
            ["Photo"],
            None,
            "{id?} (default: the active photo, which must be a virtual copy) → {master}: swaps the copy's settings, History, metadata, rating, flag and label with its master's, so the master photo carries the copy's edit and the copy the original's; undoable",
            is_virtual_copy,
            |s, p| {
                let id = s.photo_or_active(p, "photo.setCopyAsOriginal")?;
                let master = set_copy_as_original(s, id)?;
                s.selection = Selection::single(master);
                Ok(json!({"master": master.0}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "photo.virtualCopy",
                "Create Virtual Copy",
                ["Photo"],
                Some("Cmd+'"),
                "{ids?, name?} → {ids: [new photo ids]}: a new catalog entry sharing the original file, with independent settings; stacked with its original and named `name` or \"Copy N\"",
                has_selection,
                |s, p| {
                    let targets = s.targets(p)?;
                    let name = str_param(p, "name").filter(|n| !n.trim().is_empty()).map(str::to_string);
                    let names = virtual_copy_names(s, &targets, name.as_deref())?;
                    let mut made = Vec::new();
                    for (t, name) in targets.into_iter().zip(names) {
                        if let Some(name) = name
                            && let Some(id) = virtual_copy(s, t, &name)?
                        {
                            made.push(id);
                        }
                    }
                    s.merge_undo(made.len(), "Create Virtual Copy");
                    if let Some(last) = made.last() {
                        s.selection = Selection { ids: made.clone(), active: Some(*last) };
                    }
                    Ok(json!({"ids": made.iter().map(|i| i.0).collect::<Vec<_>>()}))
                }
            )
        },
        cmd!(
            "stack.group",
            "Group into Stack",
            ["Photo", "Stack"],
            Some("Cmd+G"),
            "{ids?, top?: photoId (default: the active photo), collapsed?: bool (default true)}: stacks the photos are already in are merged",
            has_selection,
            |s, p| {
                let targets = s.targets(p)?;
                let top = p
                    .get("top")
                    .and_then(Value::as_u64)
                    .map(PhotoId)
                    .or(s.selection.active.filter(|a| targets.contains(a)))
                    .or(targets.first().copied())
                    .ok_or_else(|| bad("stack.group", "no photos"))?;
                let op = s
                    .catalog
                    .group_ops(top, &targets, bool_or(p, "collapsed", true))
                    .ok_or_else(|| bad("stack.group", "select at least two photos"))?;
                s.commit("Group into Stack", op)?;
                let st = s.catalog.stack_of(top).map(|st| (st.id.0, st.photos.len())).unwrap_or_default();
                s.selection = Selection::single(top);
                Ok(json!({"stack": st.0, "count": st.1}))
            }
        ),
        CommandSpec {
            explicit_targets: true,
            ..cmd!("stack.ungroup", "Ungroup Stack", ["Photo", "Stack"], Some("Cmd+Shift+G"), "{ids?}", in_stack, |s, p| {
                let ops = s.catalog.ungroup_ops(&s.targets(p)?);
                Ok(json!({"ungrouped": commit_ops(s, "Ungroup Stack", ops)?}))
            })
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!("stack.remove", "Remove from Stack", ["Photo", "Stack"], None, "{ids?}", in_stack, |s, p| {
                let ops = s.catalog.remove_from_stacks_ops(&s.targets(p)?);
                Ok(json!({"changed": commit_ops(s, "Remove from Stack", ops)?}))
            })
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "stack.setTop",
                "Set as Top of Stack",
                ["Photo", "Stack"],
                Some("Shift+S"),
                "{id?} (default: the active photo)",
                in_stack,
                |s, p| {
                    let id = s.photo_or_active(p, "stack.setTop")?;
                    let op = s.catalog.set_top_ops(id);
                    Ok(json!({"changed": commit_ops(s, "Set Top of Stack", op.into_iter().collect())?}))
                }
            )
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!("stack.moveUp", "Move Up in Stack", ["Photo", "Stack"], None, "{id?}: one place towards the top", in_stack, |s, p| {
                let id = s.photo_or_active(p, "stack.moveUp")?;
                let op = s.catalog.move_in_stack_ops(id, -1);
                Ok(json!({"changed": commit_ops(s, "Move in Stack", op.into_iter().collect())?}))
            })
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!("stack.moveDown", "Move Down in Stack", ["Photo", "Stack"], None, "{id?}: one place away from the top", in_stack, |s, p| {
                let id = s.photo_or_active(p, "stack.moveDown")?;
                let op = s.catalog.move_in_stack_ops(id, 1);
                Ok(json!({"changed": commit_ops(s, "Move in Stack", op.into_iter().collect())?}))
            })
        },
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "stack.split",
                "Split Stack",
                ["Photo", "Stack"],
                None,
                "{id?}: this photo and the ones after it become their own stack",
                in_stack,
                |s, p| {
                    let id = s.photo_or_active(p, "stack.split")?;
                    let op = s.catalog.split_stack_ops(id).ok_or_else(|| bad("stack.split", "pick a photo below the top of a stack"))?;
                    Ok(json!({"changed": commit_ops(s, "Split Stack", vec![op])?}))
                }
            )
        },
        // `ids` names the stacks' photos without selecting them (a click on a stack badge)
        CommandSpec {
            explicit_targets: true,
            ..cmd!(
                "stack.toggle",
                "Expand/Collapse Stack",
                ["Photo", "Stack"],
                Some("S"),
                "{ids?, collapsed?: bool}: the stacks of the named photos (else of the selection)",
                in_stack,
                |s, p| {
                    let stacks = stacks_of(s, &s.targets(p)?);
                    if stacks.is_empty() {
                        return Err(bad("stack.toggle", "none of the photos is in a stack"));
                    }
                    let first = stacks.first().and_then(|id| s.catalog.stack(*id)).map(|st| st.collapsed).unwrap_or(false);
                    let collapsed = bool_or(p, "collapsed", !first);
                    set_collapsed(s, stacks, collapsed, if collapsed { "Collapse Stack" } else { "Expand Stack" })
                }
            )
        },
        cmd!("stack.expandAll", "Expand All Stacks", ["Photo", "Stack"], None, "{}", has_stacks, |s, _| {
            let all: Vec<StackId> = s.catalog.stacks().map(|st| st.id).collect();
            set_collapsed(s, all, false, "Expand All Stacks")
        }),
        cmd!("stack.collapseAll", "Collapse All Stacks", ["Photo", "Stack"], None, "{}", has_stacks, |s, _| {
            let all: Vec<StackId> = s.catalog.stacks().map(|st| st.id).collect();
            set_collapsed(s, all, true, "Collapse All Stacks")
        }),
        cmd!(
            "stack.auto",
            "Auto-Stack by Capture Time",
            [],
            None,
            "{gap?: seconds between consecutive captures (default 60), top?: \"first\" (the first photo in time, default), \"raw\" or \"jpeg\" (a raw file, or a JPEG or other non-raw image, goes on top of each stack; a stack without one keeps the first photo), ids? (default: the selection if several photos, else the current view), preview?: bool} → {stacks, photos}",
            always,
            |s, p| {
                let gap = f64_or(p, "gap", 60.0).max(0.0);
                let explicit = p.get("ids").is_some();
                let pool = if explicit || s.selection.ids.len() > 1 { s.targets(p)? } else { s.visible_cloned() };
                let top = match str_param(p, "top") {
                    None => StackTop::First,
                    Some("first") => StackTop::First,
                    Some("raw") => StackTop::Raw,
                    Some("jpeg") => StackTop::Jpeg,
                    Some(other) => return Err(bad("stack.auto", format!("top: unknown choice {other:?}"))),
                };
                let mut groups = s.catalog.auto_stack_groups(&pool, gap);
                s.catalog.auto_stack_tops(&mut groups, top);
                let photos: usize = groups.iter().map(Vec::len).sum();
                if bool_or(p, "preview", false) {
                    return Ok(json!({"stacks": groups.len(), "photos": photos}));
                }
                let mut ops = Vec::new();
                for g in &groups {
                    ops.extend(s.catalog.group_ops(g[0], g, true));
                }
                commit_ops(s, "Auto-Stack", ops)?;
                fix_active(s);
                Ok(json!({"stacks": groups.len(), "photos": photos}))
            }
        ),
    ]
}
