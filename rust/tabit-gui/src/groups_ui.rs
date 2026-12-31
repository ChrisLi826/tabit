//! Tab groups as movable blocks (Python `_blocks`, `_move_block`,
//! `_drop_group`, the row drop rules and `_remote_group_op`).
//!
//! Everything here is pure: it works on `(tab id, group colour)` slots in
//! sidebar order and hands back a new order. `app.rs` applies the result
//! to its `TabEntry` list and the GTK rows.

use crate::app::{TabEntry, TabitApp};
use crate::theme::{all_group_colors, group_hex_map, BASE_GROUP_COLORS};
use std::collections::HashMap;
use tabit_core::config::save_settings;
use tabit_core::lang::{tr, trf};
use tabit_vte::gtk::{add_class, remove_class};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

/// One sidebar tab: its id and its group colour.
pub type Slot = (String, Option<String>);

/// A movable piece of the sidebar: a loose tab, or a whole group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    /// Index into the slots.
    Tab(usize),
    /// Colour and the indexes of all its members, in order.
    Group(String, Vec<usize>),
}

/// Python `_blocks`: a group is placed where its first member is.
pub fn blocks(slots: &[Slot]) -> Vec<Block> {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for (i, (_, color)) in slots.iter().enumerate() {
        match color {
            Some(c) => {
                if !seen.insert(c.as_str()) {
                    continue;
                }
                let members = slots
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, m))| m.as_deref() == Some(c.as_str()))
                    .map(|(j, _)| j)
                    .collect();
                out.push(Block::Group(c.clone(), members));
            }
            None => out.push(Block::Tab(i)),
        }
    }
    out
}

/// Python `_apply_block_order`: the slot indexes in their new order.
/// Group members end up next to each other.
pub fn flatten(blocks: &[Block]) -> Vec<usize> {
    let mut out = Vec::new();
    for b in blocks {
        match b {
            Block::Tab(i) => out.push(*i),
            Block::Group(_, m) => out.extend(m.iter().copied()),
        }
    }
    out
}

/// Slots put in the given index order.
pub fn reorder(slots: &[Slot], order: &[usize]) -> Vec<Slot> {
    order.iter().map(|&i| slots[i].clone()).collect()
}

/// Python `_move_block`: swap the matching block with its neighbour.
/// `None` when nothing matches or it is already at that end.
pub fn move_block(slots: &[Slot], is_it: impl Fn(&Block) -> bool, delta: isize) -> Option<Vec<usize>> {
    let mut bl = blocks(slots);
    let bi = bl.iter().position(is_it)?;
    let j = bi as isize + delta;
    if j < 0 || j as usize >= bl.len() {
        return None;
    }
    bl.swap(bi, j as usize);
    Some(flatten(&bl))
}

/// Move the group of `color` one block up (-1) or down (+1).
pub fn move_group(slots: &[Slot], color: &str, delta: isize) -> Option<Vec<usize>> {
    move_block(slots, |b| matches!(b, Block::Group(c, _) if c == color), delta)
}

/// Python `_drop_group`: a group dragged by its header and dropped on the
/// row of slot `target`, in its top half when `before`.
pub fn drop_group(slots: &[Slot], color: &str, target: usize, before: bool) -> Option<Vec<usize>> {
    let tcolor = slots.get(target)?.1.clone();
    if tcolor.as_deref() == Some(color) {
        return None; // dropped on its own group
    }
    let mut bl = blocks(slots);
    let gi = bl
        .iter()
        .position(|b| matches!(b, Block::Group(c, _) if c == color))?;
    let mut ti = match &tcolor {
        Some(tc) => bl
            .iter()
            .position(|b| matches!(b, Block::Group(c, _) if c == tc))?,
        None => bl.iter().position(|b| *b == Block::Tab(target))?,
    };
    let grp = bl.remove(gi);
    if gi < ti {
        ti -= 1;
    }
    bl.insert(if before { ti } else { ti + 1 }, grp);
    Some(flatten(&bl))
}

/// Python `_move_session`: move tab `idx` one step. Inside a group it
/// swaps with a neighbour member, and past the group's edge it leaves the
/// group and parks just outside it. A loose tab swaps with a loose
/// neighbour, jumps over a folded group whole, and joins an open group at
/// its near edge. `None` when nothing moves.
pub fn move_session(slots: &[Slot], collapsed: &HashSet<String>, idx: usize, delta: isize) -> Option<Vec<Slot>> {
    // work on the order shown: each group's tabs together
    let id = slots.get(idx)?.0.clone();
    let mut s = reorder(slots, &flatten(&blocks(slots)));
    let idx = s.iter().position(|x| x.0 == id)?;
    let color = s[idx].1.clone();
    let mut bl = blocks(&s);
    if let Some(g) = color {
        let gb = bl.iter().position(|b| matches!(b, Block::Group(c, _) if *c == g))?;
        let Block::Group(_, members) = &mut bl[gb] else { return None };
        let gi = members.iter().position(|&m| m == idx)?;
        let last = members.len() - 1;
        if (delta < 0 && gi == 0) || (delta > 0 && gi == last) {
            s[idx].1 = None;
            let mut bl = blocks(&s);
            let bi = bl.iter().position(|b| *b == Block::Tab(idx))?;
            if let Some(mut gpos) = bl.iter().position(|b| matches!(b, Block::Group(c, _) if *c == g)) {
                let t = bl.remove(bi);
                if bi < gpos {
                    gpos -= 1;
                }
                bl.insert(if delta < 0 { gpos } else { gpos + 1 }, t);
            }
            return Some(reorder(&s, &flatten(&bl)));
        }
        let j = (gi as isize + delta) as usize;
        members.swap(gi, j);
        return Some(reorder(&s, &flatten(&bl)));
    }
    let bi = bl.iter().position(|b| *b == Block::Tab(idx))?;
    let j = bi as isize + delta;
    if j < 0 || j as usize >= bl.len() {
        return None;
    }
    let j = j as usize;
    match bl[j].clone() {
        Block::Group(c, mut members) if !collapsed.contains(&c) => {
            // an open group: join at the near edge
            s[idx].1 = Some(c.clone());
            if delta > 0 {
                members.insert(0, idx);
            } else {
                members.push(idx);
            }
            bl[j] = Block::Group(c, members);
            bl.remove(bi);
        }
        _ => bl.swap(bi, j),
    }
    Some(reorder(&s, &flatten(&bl)))
}

/// Where a drop on a tab row lands (Python `_row_drop_zone`): the top
/// and bottom quarters reorder, the middle half joins the group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropZone {
    Above,
    Into,
    Below,
}

pub fn drop_zone(y: f64, height: f64) -> DropZone {
    let h = if height > 0.0 { height } else { 1.0 };
    if y < h * 0.25 {
        DropZone::Above
    } else if y > h * 0.75 {
        DropZone::Below
    } else {
        DropZone::Into
    }
}

/// What a tab drop changes: the new slots (colours set) and the
/// group that must unfold, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabDrop {
    pub slots: Vec<Slot>,
    pub unfold: Option<String>,
}

/// Python `_on_row_drop` case 2: a tab dropped on a group header joins
/// that group, as its first member.
pub fn drop_tab_on_header(slots: &[Slot], dragged: usize, color: &str) -> Option<TabDrop> {
    let mut rows = slots.to_vec();
    if dragged >= rows.len() {
        return None;
    }
    let mut d = rows.remove(dragged);
    d.1 = Some(color.to_string());
    let idx = rows
        .iter()
        .position(|(_, c)| c.as_deref() == Some(color))
        .unwrap_or(rows.len());
    rows.insert(idx, d);
    Some(TabDrop { slots: rows, unfold: Some(color.to_string()) })
}

/// Python `_on_row_drop` case 3: a tab dropped on another tab. In the
/// middle it groups with it (a new colour when the target has none,
/// `fresh` picks it); above or below it moves there and takes the
/// target's group, or leaves its own group next to a loose tab.
pub fn drop_tab_on_tab(
    slots: &[Slot],
    dragged: usize,
    target: usize,
    zone: DropZone,
    fresh: impl FnOnce(&HashSet<String>) -> String,
) -> Option<TabDrop> {
    if dragged == target || dragged >= slots.len() || target >= slots.len() {
        return None;
    }
    let mut rows = slots.to_vec();
    if zone == DropZone::Into {
        let color = match rows[target].1.clone() {
            Some(c) => c,
            None => {
                let c = fresh(&used_colors(slots));
                rows[target].1 = Some(c.clone());
                c
            }
        };
        rows[dragged].1 = Some(color.clone());
        return Some(TabDrop { slots: rows, unfold: Some(color) });
    }
    let tgroup = rows[target].1.clone();
    rows[dragged].1 = tgroup.clone();
    let target_id = rows[target].0.clone();
    let d = rows.remove(dragged);
    let ti = rows.iter().position(|(id, _)| *id == target_id)?;
    rows.insert(if zone == DropZone::Above { ti } else { ti + 1 }, d);
    Some(TabDrop { slots: rows, unfold: tgroup })
}

pub fn used_colors(slots: &[Slot]) -> HashSet<String> {
    slots.iter().filter_map(|(_, c)| c.clone()).collect()
}

/// Python `_relayout`: forget the names and folds of colours no tab uses
/// now. Gives (names changed, folds changed).
pub fn prune_groups(names: &mut Map<String, Value>, collapsed: &mut HashSet<String>, used: &HashSet<String>) -> (bool, bool) {
    let (n0, c0) = (names.len(), collapsed.len());
    names.retain(|c, _| used.contains(c));
    collapsed.retain(|c| used.contains(c));
    (names.len() != n0, collapsed.len() != c0)
}

/// A row of the tab list, for Ctrl+PageUp/Down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavItem {
    Header(String),
    Tab(String),
}

/// The rows the tab list shows, in order, as `rebuild_sidebar` adds
/// them: a header before each group, its members only while unfolded or
/// while a filter is typed. `tabs`: (id, colour, matches the filter).
/// `keep`, the tab shown now, stays at its place even when hidden, so a
/// step goes on from there (Python keeps `current` in its row list).
pub fn shown_items(tabs: &[(&str, Option<&str>, bool)], collapsed: &HashSet<String>, filtering: bool, keep: Option<&str>) -> Vec<NavItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for &(id, color, matches) in tabs {
        let kept = keep == Some(id);
        if !matches && !kept {
            continue;
        }
        if let Some(c) = color {
            if matches && seen.insert(c) {
                out.push(NavItem::Header(c.to_string()));
            }
            if collapsed.contains(c) && !filtering && !kept {
                continue;
            }
        }
        out.push(NavItem::Tab(id.to_string()));
    }
    out
}

/// Python `_navigate_session`: the row after (or before) `current`,
/// round the end. A header is a stop of its own: landing on it opens
/// nothing. With no current row, the first (or last) one.
pub fn step_item(items: &[NavItem], current: Option<&NavItem>, delta: isize) -> Option<NavItem> {
    if items.is_empty() {
        return None;
    }
    let n = items.len() as isize;
    let j = match current.and_then(|c| items.iter().position(|i| i == c)) {
        Some(i) => (i as isize + delta).rem_euclid(n),
        None if delta > 0 => 0,
        None => n - 1,
    };
    Some(items[j as usize].clone())
}

/// A small random index (no rand crate): good enough to pick a colour.
fn rand_index(n: usize) -> usize {
    use std::time::{SystemTime, UNIX_EPOCH};
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize ^ (d.as_secs() as usize))
        .unwrap_or(0);
    if n == 0 {
        0
    } else {
        ns % n
    }
}

/// Python `_new_group_color`: a free base colour, else a free rgb one,
/// else any.
pub fn new_group_color(used: &HashSet<String>) -> String {
    let free_base: Vec<&str> = BASE_GROUP_COLORS
        .iter()
        .map(|(c, _)| *c)
        .filter(|c| !used.contains(*c))
        .collect();
    if !free_base.is_empty() {
        return free_base[rand_index(free_base.len())].to_string();
    }
    let all = all_group_colors();
    let free_rgb: Vec<&String> = all
        .iter()
        .map(|(c, _)| c)
        .filter(|c| c.starts_with("rgb") && !used.contains(*c))
        .collect();
    if !free_rgb.is_empty() {
        return free_rgb[rand_index(free_rgb.len())].clone();
    }
    all[rand_index(all.len())].0.clone()
}

/// Groups state the group operations work on.
#[derive(Debug, Clone, Default)]
pub struct GroupState {
    pub slots: Vec<Slot>,
    pub names: Map<String, Value>,
    pub collapsed: HashSet<String>,
}

impl GroupState {
    /// Python `_recolor_group`: members, name and fold move to `new`.
    pub fn recolor(&mut self, color: &str, new: &str) {
        for s in &mut self.slots {
            if s.1.as_deref() == Some(color) {
                s.1 = Some(new.to_string());
            }
        }
        if let Some(n) = self.names.remove(color) {
            self.names.insert(new.to_string(), n);
        }
        if self.collapsed.remove(color) {
            self.collapsed.insert(new.to_string());
        }
    }

    /// Python `_ungroup`: tabs stay, without a group; name and fold go.
    pub fn ungroup(&mut self, color: &str) {
        for s in &mut self.slots {
            if s.1.as_deref() == Some(color) {
                s.1 = None;
            }
        }
        self.names.remove(color);
        self.collapsed.remove(color);
    }

    /// Set (or clear, when blank) the group's custom name.
    pub fn rename(&mut self, color: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            self.names.remove(color);
        } else {
            self.names.insert(color.to_string(), json!(name));
        }
    }
}

/// Python `_remote_group_op`: one phone request may carry several of
/// `loose`, `color`, `name`, `collapsed`, `delta` and `ungroup`. Every
/// check runs before the first change, then they apply in that order.
pub fn remote_group_op(st: &mut GroupState, color: &str, body: &Value) -> Result<(), (u16, Value)> {
    let err = |code: u16, msg: &str| Err((code, json!({ "error": msg })));
    let hex = group_hex_map();
    let used = used_colors(&st.slots);
    if !hex.contains_key(color) {
        return err(404, "no such group");
    }
    let has = |k: &str| body.get(k).is_some();
    let name = body.get("name");
    if has("name") {
        match name.and_then(|v| v.as_str()) {
            Some(n) if n.trim().chars().count() <= 40 => {}
            _ => return err(400, "name up to 40 characters"),
        }
    }
    let new = match body.get("color") {
        None => color.to_string(),
        Some(v) => match v.as_str() {
            Some(c) if hex.contains_key(c) => c.to_string(),
            _ => return err(400, "unknown group colour"),
        },
    };
    if new != color && used.contains(&new) {
        return err(409, "that colour has a group");
    }
    if truthy(body.get("loose")) {
        // the tabs without a group become one, in this free colour
        if used.contains(color) {
            return err(409, "that colour has a group");
        }
        if !st.slots.iter().any(|s| s.1.is_none()) {
            return err(404, "no tabs without a group");
        }
        for s in &mut st.slots {
            if s.1.is_none() {
                s.1 = Some(color.to_string());
            }
        }
    } else if !used.contains(color) {
        return err(404, "no such group");
    }
    let mut color = color.to_string();
    if new != color {
        st.recolor(&color, &new);
        color = new;
    }
    if let Some(n) = name.and_then(|v| v.as_str()) {
        st.rename(&color, n);
    }
    if let Some(c) = body.get("collapsed") {
        if truthy(Some(c)) {
            st.collapsed.insert(color.clone());
        } else {
            st.collapsed.remove(&color);
        }
    }
    if let Some(d) = body.get("delta").and_then(|v| v.as_i64()).filter(|d| *d == -1 || *d == 1) {
        if let Some(order) = move_group(&st.slots, &color, d as isize) {
            st.slots = reorder(&st.slots, &order);
        }
    }
    if truthy(body.get("ungroup")) {
        st.ungroup(&color);
    }
    Ok(())
}

/// Python truthiness for a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

impl TabitApp {
    /// The sidebar order, group names and folds, for `groups_ui`.
    pub(crate) fn group_state(&self) -> GroupState {
        GroupState {
            slots: self.tabs.iter().map(|t| (t.id.clone(), t.saved.color.clone())).collect(),
            names: self.group_names.clone(),
            collapsed: self.collapsed_groups.clone(),
        }
    }

    /// Take a changed `GroupState` back: tab order, colour stripes,
    /// names and folds; redraw and save (Python `_relayout` + saves).
    pub(crate) fn apply_group_state(&mut self, st: GroupState) {
        let mut by_id: HashMap<String, TabEntry> = self.tabs.drain(..).map(|t| (t.id.clone(), t)).collect();
        for (id, color) in st.slots {
            let Some(mut t) = by_id.remove(&id) else {
                continue;
            };
            if t.saved.color != color {
                if let Some(ref prev) = t.saved.color {
                    remove_class(t.group_bar, &format!("grp-{prev}"));
                }
                if let Some(ref c) = color {
                    add_class(t.group_bar, &format!("grp-{c}"));
                }
                t.saved.color = color;
            }
            self.tabs.push(t);
        }
        self.tabs.extend(by_id.into_values());
        if self.group_names != st.names {
            self.group_names = st.names;
            let mut p = Map::new();
            p.insert("group_names".into(), Value::Object(self.group_names.clone()));
            let _ = save_settings(&self.cfg_dir.join("settings.json"), &p);
        }
        self.collapsed_groups = st.collapsed;
        self.rebuild_sidebar();
        self.save_state_soon();
    }
}

// ---- GTK: group header menu, Ctrl+click marks, drag and drop ----------

use libc::{c_char, c_int, c_uint, c_ulong, c_void};
use std::cell::RefCell;
use tabit_vte::events::{connect_event, connect_ptr, connect_void, idle_add};
use tabit_vte::gtk::{
    cstr, event_button, event_type, gtk_list_box_select_row, gtk_menu_item_new_with_label, gtk_menu_new,
    gtk_menu_popup_at_pointer, gtk_menu_shell_append, gtk_widget_destroy,
    gtk_widget_show_all, GDK_CONTROL_MASK,
};

#[repr(C)]
struct GtkTargetEntry {
    target: *const c_char,
    flags: c_uint,
    info: c_uint,
}

type DestroyFn = extern "C" fn(*mut c_void, *mut c_void);

extern "C" {
    fn gtk_drag_source_set(w: *mut c_void, mask: c_uint, t: *const GtkTargetEntry, n: c_int, actions: c_uint);
    fn gtk_drag_dest_set(w: *mut c_void, flags: c_uint, t: *const GtkTargetEntry, n: c_int, actions: c_uint);
    fn gtk_drag_finish(ctx: *mut c_void, success: c_int, del: c_int, time: c_uint);
    fn g_signal_connect_data(
        instance: *mut c_void,
        signal: *const c_char,
        handler: *const c_void,
        data: *mut c_void,
        destroy: Option<DestroyFn>,
        flags: c_uint,
    ) -> c_ulong;
}

const GDK_BUTTON1_MASK: c_uint = 1 << 8;
const GDK_ACTION_MOVE: c_uint = 1 << 2;
const GTK_TARGET_SAME_APP: c_uint = 1;
const GTK_DEST_DEFAULT_MOTION: c_uint = 1;
const GDK_BUTTON_PRESS: c_int = 4;
const DROP_CLASSES: [&str; 3] = ["drop-into", "drop-above", "drop-below"];

/// What a sidebar row is, as a drag source or a drop target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    Tab(String),
    Header(String),
}

thread_local! {
    /// The row being dragged.
    static DRAGGED: RefCell<Option<(RowKey, usize)>> = const { RefCell::new(None) };
    /// Sidebar rows by address: what each one is.
    static ROWS: RefCell<HashMap<usize, RowKey>> = RefCell::new(HashMap::new());
    /// The row under the last left press, and the row showing a drop mark.
    static PRESS_ROW: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MARKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// The header fold waiting out the double-click time (GLib source id).
    static HDR_TOGGLE: std::cell::Cell<c_uint> = const { std::cell::Cell::new(0) };
    /// A double-click's release is not a click.
    static IGNORE_RELEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const GDK_2BUTTON_PRESS: c_int = 5;

fn cancel_header_toggle() {
    extern "C" {
        fn g_source_remove(id: c_uint) -> c_int;
    }
    let id = HDR_TOGGLE.with(|h| h.replace(0));
    if id != 0 {
        unsafe { g_source_remove(id) };
    }
}

/// Whether a row drag is going on (a header release then is no click).
pub fn drag_active() -> bool {
    DRAGGED.with(|d| d.borrow().is_some())
}

fn targets() -> [GtkTargetEntry; 1] {
    [GtkTargetEntry { target: c"TABIT_ROW".as_ptr(), flags: GTK_TARGET_SAME_APP, info: 0 }]
}

#[repr(C)]
#[derive(Default)]
struct Alloc {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
}

extern "C" {
    fn gtk_list_box_get_row_at_y(lb: *mut c_void, y: c_int) -> *mut c_void;
    fn gtk_widget_get_allocation(w: *mut c_void, a: *mut Alloc);
    fn gdk_event_get_coords(ev: *const c_void, x: *mut f64, y: *mut f64) -> c_int;
}

/// The row at listbox height `y`: (row, y inside it, its height).
fn row_at(listbox: *mut c_void, y: f64) -> Option<(usize, f64, f64)> {
    let row = unsafe { gtk_list_box_get_row_at_y(listbox, y as c_int) };
    if row.is_null() {
        return None;
    }
    let mut a = Alloc::default();
    unsafe { gtk_widget_get_allocation(row, &mut a) };
    Some((row as usize, y - a.y as f64, a.h as f64))
}

fn key_of(row: usize) -> Option<RowKey> {
    ROWS.with(|r| r.borrow().get(&row).cloned())
}

fn clear_mark() {
    let m = MARKED.with(|m| m.replace(0));
    if m != 0 {
        for c in DROP_CLASSES {
            remove_class(m as *mut c_void, c);
        }
    }
}

fn event_y(ev: *const c_void) -> f64 {
    let (mut x, mut y) = (0.0, 0.0);
    unsafe { gdk_event_get_coords(ev, &mut x, &mut y) };
    y
}

/// `drag-motion` / `drag-drop` on the list: (widget, context, x, y, time, data).
extern "C" fn on_drag_motion(lb: *mut c_void, _ctx: *mut c_void, _x: c_int, y: c_int, _t: c_uint, _d: *mut c_void) -> c_int {
    tabit_vte::events::guarded("drag-motion", 0, || {
        clear_mark();
        if let Some((row, ry, h)) = row_at(lb, y as f64) {
            let cls = match key_of(row) {
                Some(RowKey::Header(_)) => "drop-into",
                Some(RowKey::Tab(_)) => match drop_zone(ry, h) {
                    DropZone::Above => "drop-above",
                    DropZone::Into => "drop-into",
                    DropZone::Below => "drop-below",
                },
                None => return 0,
            };
            add_class(row as *mut c_void, cls);
            MARKED.with(|m| m.set(row));
        }
        0 // DEST_DEFAULT_MOTION sets the drag status
    })
}

extern "C" fn on_drag_drop(lb: *mut c_void, ctx: *mut c_void, _x: c_int, y: c_int, time: c_uint, _d: *mut c_void) -> c_int {
    tabit_vte::events::guarded("drag-drop", 0, || {
        clear_mark();
        // the idle below rebuilds the list and may free the dragged row:
        // take its style off now, and leave drag-end nothing to touch
        let dragged = DRAGGED.with(|d| d.borrow_mut().take());
        if let Some((_, row)) = &dragged {
            remove_class(*row as *mut c_void, "dragging");
        }
        unsafe { gtk_drag_finish(ctx, 1, 0, time) };
        let target = row_at(lb, y as f64).and_then(|(row, ry, h)| key_of(row).map(|k| (k, ry, h)));
        if let (Some((src, _)), Some((target, ry, h))) = (dragged, target) {
            // change the list after GTK is done with this drag
            idle_add(move || {
                if let Some(app) = crate::chrome::app_rc() {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.drop_row(&src, &target, ry, h);
                    }
                }
            });
        }
        1
    })
}

extern "C" fn on_drag_leave(_lb: *mut c_void, _ctx: *mut c_void, _t: c_uint, _d: *mut c_void) {
    tabit_vte::events::guarded("drag-leave", (), clear_mark);
}

fn connect_raw(w: *mut c_void, sig: &std::ffi::CStr, handler: *const c_void) {
    unsafe { g_signal_connect_data(w, sig.as_ptr(), handler, std::ptr::null_mut(), None, 0) };
}

fn purge_dnd_addrs(addrs: &[usize]) {
    if addrs.is_empty() {
        return;
    }
    MARKED.with(|m| {
        if addrs.contains(&m.get()) {
            m.set(0);
        }
    });
    PRESS_ROW.with(|p| {
        if addrs.contains(&p.get()) {
            p.set(0);
        }
    });
    DRAGGED.with(|d| {
        let drop_it = d.borrow().as_ref().is_some_and(|(_, r)| addrs.contains(r));
        if drop_it {
            *d.borrow_mut() = None;
        }
    });
}

/// Remove a destroyed/closing sidebar row from all DND pointer tables.
pub fn forget_row(row: *mut c_void) {
    if row.is_null() {
        return;
    }
    let addr = row as usize;
    ROWS.with(|r| {
        r.borrow_mut().remove(&addr);
    });
    HEADERS.with(|h| h.borrow_mut().retain(|_, &mut v| v != addr));
    purge_dnd_addrs(&[addr]);
}

/// Note what a sidebar row is, for clicks and drag and drop on the list.
pub fn enable_row_dnd(row: *mut c_void, key: RowKey) {
    if row.is_null() {
        return;
    }
    let newly_seen = ROWS.with(|r| r.borrow_mut().insert(row as usize, key).is_none());
    if newly_seen {
        let addr = row as usize;
        connect_void(row, "destroy", move || forget_row(addr as *mut c_void));
    }
}

/// Clicks, menus and drag and drop for the whole tab list (Python
/// `_enable_row_dnd`, `_on_tab_button`, `_on_header_button`). A list row
/// has no window of its own, so its own button signals never come: the
/// list takes the events and finds the row under the pointer.
pub fn install_listbox(listbox: *mut c_void) {
    let t = targets();
    unsafe {
        gtk_drag_source_set(listbox, GDK_BUTTON1_MASK, t.as_ptr(), 1, GDK_ACTION_MOVE);
        gtk_drag_dest_set(listbox, GTK_DEST_DEFAULT_MOTION, t.as_ptr(), 1, GDK_ACTION_MOVE);
    }
    connect_event(listbox, "button-press-event", move |ev| {
        let (btn, _) = event_button(ev);
        let Some((row, _, _)) = row_at(listbox, event_y(ev)) else {
            return false;
        };
        if btn == 1 && event_type(ev) == GDK_BUTTON_PRESS {
            PRESS_ROW.with(|p| p.set(row));
        }
        match key_of(row) {
            Some(RowKey::Tab(id)) => {
                if let Some(done) = on_tab_press(&id, ev) {
                    return done;
                }
                if btn == 3 {
                    if let Some(app) = crate::chrome::app_rc() {
                        if let Ok(m) = app.try_borrow() {
                            m.show_tab_context_menu(&id, ev);
                        }
                    }
                    return true;
                }
                if btn == 1 && event_type(ev) == GDK_BUTTON_PRESS {
                    if let Some(app) = crate::chrome::app_rc() {
                        if let Ok(mut m) = app.try_borrow_mut() {
                            m.tab_row_clicked(&id);
                        }
                    }
                }
                false
            }
            Some(RowKey::Header(color)) if btn == 1 && event_type(ev) == GDK_2BUTTON_PRESS => {
                // Python: double-click renames; the pending fold is dropped
                cancel_header_toggle();
                IGNORE_RELEASE.with(|c| c.set(true));
                idle_add(move || {
                    if let Some(app) = crate::chrome::app_rc() {
                        rename_group(&app, &color);
                    }
                });
                true
            }
            Some(RowKey::Header(color)) if btn == 3 => {
                cancel_header_toggle();
                let collapsed = crate::chrome::app_rc()
                    .and_then(|a| a.try_borrow().ok().map(|m| m.collapsed_groups.contains(&color)))
                    .unwrap_or(false);
                show_header_menu(collapsed, &color, ev);
                true
            }
            _ => false,
        }
    });
    // a header folds on release, so a press can still start a drag
    connect_event(listbox, "button-release-event", move |ev| {
        let (btn, _) = event_button(ev);
        let pressed = PRESS_ROW.with(|p| p.replace(0));
        let Some((row, _, _)) = row_at(listbox, event_y(ev)) else {
            return false;
        };
        if IGNORE_RELEASE.with(|c| c.replace(false)) {
            return true;
        }
        if btn != 1 || row != pressed || drag_active() {
            return false;
        }
        if let Some(RowKey::Header(color)) = key_of(row) {
            // Python waits 220 ms so a double-click can rename instead
            cancel_header_toggle();
            let src = tabit_vte::events::timeout_add(220, move || {
                HDR_TOGGLE.with(|h| h.set(0));
                if let Some(app) = crate::chrome::app_rc() {
                    if let Ok(mut m) = app.try_borrow_mut() {
                        m.toggle_group_collapse(&color);
                    }
                }
                false
            });
            HDR_TOGGLE.with(|h| h.set(src));
            return true;
        }
        false
    });
    connect_ptr(listbox, "drag-begin", move |ctx| {
        let row = PRESS_ROW.with(|p| p.get());
        if let Some(k) = key_of(row) {
            // the picture first, before the row dims as "dragging"
            set_drag_ghost(ctx, listbox, row as *mut c_void, &k);
            DRAGGED.with(|d| *d.borrow_mut() = Some((k, row)));
            add_class(row as *mut c_void, "dragging");
        }
    });
    connect_ptr(listbox, "drag-end", move |_ctx| {
        if let Some((_, row)) = DRAGGED.with(|d| d.borrow().clone()) {
            remove_class(row as *mut c_void, "dragging");
        }
        drop_ghost_widget();
        clear_mark();
        // a cancelled drag leaves nothing behind
        idle_add(|| DRAGGED.with(|d| *d.borrow_mut() = None));
    });
    connect_raw(listbox, c"drag-motion", on_drag_motion as *const c_void);
    connect_raw(listbox, c"drag-drop", on_drag_drop as *const c_void);
    connect_raw(listbox, c"drag-leave", on_drag_leave as *const c_void);
}

// ---- The drag ghost: a picture of the dragged row under the pointer ----

extern "C" {
    fn gdk_pixbuf_get_from_window(win: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int) -> *mut c_void;
    fn gdk_pixbuf_add_alpha(pb: *mut c_void, substitute: c_int, r: u8, g: u8, b: u8) -> *mut c_void;
    fn gdk_pixbuf_get_pixels(pb: *mut c_void) -> *mut u8;
    fn gdk_pixbuf_get_rowstride(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_width(pb: *mut c_void) -> c_int;
    fn gdk_pixbuf_get_height(pb: *mut c_void) -> c_int;
    fn gtk_drag_set_icon_pixbuf(ctx: *mut c_void, pb: *mut c_void, hot_x: c_int, hot_y: c_int);
    fn gtk_drag_set_icon_widget(ctx: *mut c_void, w: *mut c_void, hot_x: c_int, hot_y: c_int);
}

thread_local! {
    /// The fallback ghost row while a drag shows it; GTK does not free it.
    static GHOST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Python `_pixbuf_with_alpha`: the whole picture at `alpha` opacity.
/// `px`: RGBA rows of `rowstride` bytes.
pub fn fade_rgba(px: &mut [u8], rowstride: usize, w: usize, h: usize, alpha: f64) {
    let a = alpha.clamp(0.0, 1.0);
    for y in 0..h {
        for x in 0..w {
            let i = y * rowstride + x * 4 + 3;
            px[i] = (px[i] as f64 * a).round() as u8;
        }
    }
}

/// Python `_on_row_drag_begin`: the hot spot near the left middle, so the
/// colour stripe stays under the pointer.
pub fn ghost_hot_spot(w: i32, h: i32) -> (i32, i32) {
    ((w / 8).clamp(4, 16), (h / 2).max(4))
}

/// Python `_snapshot_widget_pixbuf`: what the row shows now, at 88%. A
/// list row has no window of its own: it is cut from the list's.
fn row_snapshot(row: *mut c_void) -> Option<*mut c_void> {
    let win = unsafe { tabit_vte::gtk::gtk_widget_get_window(row) };
    if win.is_null() {
        return None;
    }
    let mut a = Alloc::default();
    unsafe { gtk_widget_get_allocation(row, &mut a) };
    if a.w < 8 || a.h < 8 {
        return None;
    }
    let shot = unsafe { gdk_pixbuf_get_from_window(win, a.x, a.y, a.w, a.h) };
    if shot.is_null() {
        return None;
    }
    let pb = unsafe { gdk_pixbuf_add_alpha(shot, 0, 0, 0, 0) };
    unsafe { tabit_vte::gtk::g_object_unref(shot) };
    if pb.is_null() {
        return None;
    }
    unsafe {
        let (w, h, rs) = (gdk_pixbuf_get_width(pb) as usize, gdk_pixbuf_get_height(pb) as usize, gdk_pixbuf_get_rowstride(pb) as usize);
        // the last row is only as long as its pixels
        let len = rs * (h - 1) + w * 4;
        fade_rgba(std::slice::from_raw_parts_mut(gdk_pixbuf_get_pixels(pb), len), rs, w, h, 0.88);
    }
    Some(pb)
}

/// Python's fallback ghost: a small row built for the drag, the group
/// stripe, then the tab's icon and name or the group's name.
fn ghost_row(listbox: *mut c_void, key: &RowKey) -> *mut c_void {
    use tabit_vte::gtk::*;
    let app = crate::chrome::app_rc();
    let m = app.as_ref().and_then(|a| a.try_borrow().ok());
    let (color, icon, text) = match key {
        RowKey::Header(c) => {
            let names = m.as_ref().map(|m| Value::Object(m.group_names.clone()));
            (Some(c.clone()), None, format!("▾ {}", crate::theme::group_shown(c, names.as_ref()).to_uppercase()))
        }
        RowKey::Tab(id) => {
            let t = m.as_ref().and_then(|m| m.tabs.iter().find(|t| t.id == *id).map(|t| (t.saved.color.clone(), t.saved.icon.clone(), t.saved.label.clone())));
            let (c, i, l) = t.unwrap_or((None, String::new(), "tab".into()));
            (c, Some(if i.is_empty() { "utilities-terminal-symbolic".to_string() } else { i }), l)
        }
    };
    drop(m);
    unsafe {
        let bx = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        add_class(bx, "drag-ghost");
        let bar = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        gtk_widget_set_size_request(bar, 4, 22);
        add_class(bar, "group-bar");
        if let Some(c) = color {
            add_class(bar, &format!("grp-{c}"));
        }
        gtk_box_pack_start(bx, bar, 0, 0, 0);
        if let Some(i) = icon {
            gtk_box_pack_start(bx, crate::chrome::session_icon(&i), 0, 0, 0);
        }
        let lbl = gtk_label_new(cstr(&text).as_ptr());
        gtk_label_set_ellipsize(lbl, 3);
        gtk_label_set_max_width_chars(lbl, 28);
        gtk_box_pack_start(bx, lbl, 0, 0, 0);
        // about the list's width, so the ghost reads
        gtk_widget_set_size_request(bx, (gtk_widget_get_allocated_width(listbox) - 8).max(160), -1);
        gtk_widget_show_all(bx);
        bx
    }
}

/// Python `_build_drag_ghost_pixbuf` + `drag_set_icon_pixbuf`: the row's
/// picture as the drag icon, else a small built row.
fn set_drag_ghost(ctx: *mut c_void, listbox: *mut c_void, row: *mut c_void, key: &RowKey) {
    drop_ghost_widget();
    if let Some(pb) = row_snapshot(row) {
        let (hx, hy) = unsafe { ghost_hot_spot(gdk_pixbuf_get_width(pb), gdk_pixbuf_get_height(pb)) };
        unsafe {
            gtk_drag_set_icon_pixbuf(ctx, pb, hx, hy);
            tabit_vte::gtk::g_object_unref(pb);
        }
        return;
    }
    let w = ghost_row(listbox, key);
    unsafe {
        tabit_vte::gtk::g_object_ref_sink(w);
        let (hx, hy) = ghost_hot_spot(tabit_vte::gtk::gtk_widget_get_allocated_width(listbox), 22);
        gtk_drag_set_icon_widget(ctx, w, hx, hy);
    }
    GHOST.with(|g| g.set(w as usize));
}

fn drop_ghost_widget() {
    let w = GHOST.with(|g| g.replace(0));
    if w != 0 {
        unsafe {
            gtk_widget_destroy(w as *mut c_void);
            tabit_vte::gtk::g_object_unref(w as *mut c_void);
        }
    }
}

fn popup(menu: *mut c_void, ev: *const c_void) {
    // free the menu once it closes; "deactivate" comes before "activate"
    let addr = menu as usize;
    let mut freed = false;
    connect_void(menu, "deactivate", move || {
        if !std::mem::replace(&mut freed, true) {
            idle_add(move || unsafe { gtk_widget_destroy(addr as *mut c_void) });
        }
    });
    unsafe {
        gtk_widget_show_all(menu);
        gtk_menu_popup_at_pointer(menu, ev);
    }
}

fn menu_item(menu: *mut c_void, label: &str, act: impl Fn(&std::rc::Rc<RefCell<TabitApp>>) + 'static) {
    let mi = unsafe { gtk_menu_item_new_with_label(cstr(label).as_ptr()) };
    unsafe { gtk_menu_shell_append(menu, mi) };
    connect_void(mi, "activate", move || {
        if let Some(app) = crate::chrome::app_rc() {
            act(&app);
        }
    });
}

/// Python `_on_header_button` right-click menu.
pub fn show_header_menu(collapsed: bool, color: &str, ev: *const c_void) {
    let menu = unsafe { gtk_menu_new() };
    let c = color.to_string();
    let c1 = c.clone();
    menu_item(menu, if collapsed { tr("Expand group") } else { tr("Collapse group") }, move |a| {
        if let Ok(mut m) = a.try_borrow_mut() {
            m.toggle_group_collapse(&c1);
        }
    });
    let c2 = c.clone();
    menu_item(menu, tr("Rename group…"), move |a| rename_group(a, &c2));
    let c3 = c.clone();
    menu_item(menu, tr("Move group up"), move |a| {
        if let Ok(mut m) = a.try_borrow_mut() {
            m.move_group_by(&c3, -1);
        }
    });
    let c4 = c.clone();
    menu_item(menu, tr("Move group down"), move |a| {
        if let Ok(mut m) = a.try_borrow_mut() {
            m.move_group_by(&c4, 1);
        }
    });
    menu_item(menu, tr("Ungroup"), move |a| {
        if let Ok(mut m) = a.try_borrow_mut() {
            let mut st = m.group_state();
            st.ungroup(&c);
            m.apply_group_state(st);
        }
    });
    popup(menu, ev);
}

/// Python `_rename_group`: a popover by the header with the name and the
/// colour swatches; a blank name goes back to the colour's name, "None"
/// ungroups, another colour recolours the group.
pub fn rename_group(app: &std::rc::Rc<RefCell<TabitApp>>, color: &str) {
    let Some(row) = header_row_of(color) else { return };
    let Ok((cur, used, names)) = app.try_borrow().map(|b| {
        let cur = b.group_names.get(color).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let used = used_colors(&b.tabs.iter().map(|t| (t.id.clone(), t.saved.color.clone())).collect::<Vec<_>>());
        (cur, used, b.group_names.clone())
    }) else {
        return;
    };
    let color = color.to_string();
    let c0 = color.clone();
    let pop = crate::ai_dialog::show_rename_popover(row, &cur, None, Some(&c0), &used, &names, move |out| {
        let Some(app) = crate::chrome::app_rc() else { return };
        let Ok(mut m) = app.try_borrow_mut() else { return };
        let name: String = out.name.trim().chars().take(40).collect();
        let mut st = m.group_state();
        match out.color {
            None => st.ungroup(&color),
            Some(new) if new != color => {
                st.recolor(&color, &new);
                if !name.is_empty() {
                    st.rename(&new, &name);
                }
            }
            Some(_) => st.rename(&color, &name),
        }
        m.apply_group_state(st);
    });
    // the list was rebuilt: a header still selected takes the keyboard
    // back, for Space / Enter. The popover is destroyed once it closes;
    // from idle, as it may close before the change is applied.
    connect_void(pop, "destroy", || {
        idle_add(|| {
            let Some(app) = crate::chrome::app_rc() else { return };
            let Ok(mut m) = app.try_borrow_mut() else { return };
            if let (_, Some(c)) = m.sidebar_selection() {
                m.select_header(&c);
            }
        });
    });
}

/// Ctrl+click marks a tab, right-click with marks offers to group them (Python `_on_tab_button`). `None` leaves
/// the press to the caller.
pub fn on_tab_press(id: &str, ev: *const c_void) -> Option<bool> {
    let (btn, state) = event_button(ev);
    let pressed = event_type(ev) == GDK_BUTTON_PRESS;
    let app = crate::chrome::app_rc()?;
    if btn == 1 && pressed && state & GDK_CONTROL_MASK != 0 {
        app.try_borrow_mut().ok()?.toggle_mark(id);
        return Some(true);
    }
    if btn == 1 && event_type(ev) == GDK_2BUTTON_PRESS {
        // Python: double-click renames, from idle once the list is done
        let id = id.to_string();
        idle_add(move || {
            if let Some(app) = crate::chrome::app_rc() {
                TabitApp::run_prompt_rename_tab(&app, &id);
            }
        });
        return Some(true);
    }
    if btn == 3 && pressed {
        let marked = app.try_borrow().ok()?.chrome.picked.clone();
        if marked.is_empty() {
            return None;
        }
        if !marked.contains(id) {
            app.try_borrow_mut().ok()?.toggle_mark(id);
        }
        let n = app.try_borrow().ok()?.chrome.picked.len();
        let menu = unsafe { gtk_menu_new() };
        menu_item(menu, &trf(format!("Add {n} selected tabs to a group")), |a| {
            if let Ok(mut m) = a.try_borrow_mut() {
                m.group_marked();
            }
        });
        menu_item(menu, tr("Clear selection"), |a| {
            if let Ok(mut m) = a.try_borrow_mut() {
                m.clear_marks();
            }
        });
        popup(menu, ev);
        return Some(true);
    }
    None
}

/// Python `_group_marked`: reuse a group colour among the marked tabs,
/// else a new one.
pub fn group_marked_slots(slots: &mut [Slot], marked: &HashSet<String>) -> bool {
    let rows: Vec<usize> = (0..slots.len()).filter(|&i| marked.contains(&slots[i].0)).collect();
    if rows.is_empty() {
        return false;
    }
    let color = rows
        .iter()
        .find_map(|&i| slots[i].1.clone())
        .unwrap_or_else(|| new_group_color(&used_colors(slots)));
    for i in rows {
        slots[i].1 = Some(color.clone());
    }
    true
}

impl TabitApp {
    /// Keep each group's tabs together, the group where its first tab is
    /// (Python `_relayout` draws blocks, never a split group).
    pub(crate) fn normalize_group_order(&mut self) {
        let slots: Vec<Slot> = self.tabs.iter().map(|t| (t.id.clone(), t.saved.color.clone())).collect();
        let order = flatten(&blocks(&slots));
        if order.iter().enumerate().all(|(i, &j)| i == j) {
            return;
        }
        let mut old: Vec<Option<TabEntry>> = self.tabs.drain(..).map(Some).collect();
        self.tabs = order.into_iter().filter_map(|i| old[i].take()).collect();
    }

    /// Python `_relayout`: forget the names and folds of colours no tab
    /// uses now, and save only what changed. Not when the tab list could
    /// not be read: its groups are not here.
    pub(crate) fn prune_unused_groups(&mut self) {
        if self.sessions_unreadable {
            return;
        }
        let used: HashSet<String> = self.tabs.iter().filter_map(|t| t.saved.color.clone()).collect();
        let (names, folds) = prune_groups(&mut self.group_names, &mut self.collapsed_groups, &used);
        let mut p = Map::new();
        if names {
            p.insert("group_names".into(), Value::Object(self.group_names.clone()));
        }
        if folds {
            p.insert("collapsed_groups".into(), self.collapsed_groups.iter().map(|c| json!(c)).collect());
        }
        if !p.is_empty() {
            let _ = save_settings(&self.cfg_dir.join("settings.json"), &p);
        }
    }

    pub(crate) fn move_group_by(&mut self, color: &str, delta: isize) {
        let mut st = self.group_state();
        if let Some(order) = move_group(&st.slots, color, delta) {
            st.slots = reorder(&st.slots, &order);
            self.apply_group_state(st);
        }
    }

    fn toggle_mark(&mut self, id: &str) {
        let Some(row) = self.tabs.iter().find(|t| t.id == id).map(|t| t.row) else {
            return;
        };
        if self.chrome.picked.remove(id) {
            remove_class(row, "marked");
        } else {
            self.chrome.picked.insert(id.to_string());
            add_class(row, "marked");
        }
    }

    pub(crate) fn clear_marks(&mut self) {
        for t in &self.tabs {
            remove_class(t.row, "marked");
        }
        self.chrome.picked.clear();
    }

    fn group_marked(&mut self) {
        let mut st = self.group_state();
        let marked = self.chrome.picked.clone();
        self.clear_marks();
        if group_marked_slots(&mut st.slots, &marked) {
            self.apply_group_state(st);
        }
    }

    /// Apply a drop of `src` on `target` (Python `_on_row_drop`).
    fn drop_row(&mut self, src: &RowKey, target: &RowKey, y: f64, h: f64) {
        let mut st = self.group_state();
        let idx = |id: &str| st.slots.iter().position(|s| s.0 == id);
        let first_of = |c: &str| st.slots.iter().position(|s| s.1.as_deref() == Some(c));
        let before = y < h.max(1.0) / 2.0;
        let mut unfold = None;
        let mut select = None;
        match (src, target) {
            (RowKey::Header(c), RowKey::Tab(tid)) => {
                let Some(ti) = idx(tid) else { return };
                let Some(o) = drop_group(&st.slots, c, ti, before) else { return };
                st.slots = reorder(&st.slots, &o);
            }
            (RowKey::Header(c), RowKey::Header(tc)) => {
                let Some(ti) = first_of(tc) else { return };
                let Some(o) = drop_group(&st.slots, c, ti, before) else { return };
                st.slots = reorder(&st.slots, &o);
            }
            (RowKey::Tab(id), RowKey::Header(tc)) => {
                let Some(di) = idx(id) else { return };
                let Some(d) = drop_tab_on_header(&st.slots, di, tc) else { return };
                st.slots = d.slots;
                unfold = d.unfold;
                select = Some(id.clone());
            }
            (RowKey::Tab(id), RowKey::Tab(tid)) => {
                let (Some(di), Some(ti)) = (idx(id), idx(tid)) else { return };
                let Some(d) = drop_tab_on_tab(&st.slots, di, ti, drop_zone(y, h), new_group_color) else {
                    return;
                };
                st.slots = d.slots;
                unfold = d.unfold;
                select = Some(id.clone());
            }
        }
        if let Some(c) = unfold {
            st.collapsed.remove(&c);
        }
        self.apply_group_state(st);
        if let Some(row) = select.and_then(|id| self.tabs.iter().find(|t| t.id == id).map(|t| t.row)) {
            unsafe { gtk_list_box_select_row(self.listbox, row) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, c: Option<&str>) -> Slot {
        (id.to_string(), c.map(str::to_string))
    }

    fn ids(slots: &[Slot]) -> Vec<&str> {
        slots.iter().map(|(i, _)| i.as_str()).collect()
    }

    fn sample() -> Vec<Slot> {
        // a, [red: b, d], c, [blue: e]
        vec![s("a", None), s("b", Some("red")), s("c", None), s("d", Some("red")), s("e", Some("blue"))]
    }

    #[test]
    fn the_drag_ghost_is_the_row_at_88_percent_held_by_its_stripe() {
        // two RGBA pixels a row, rows padded to 12 bytes
        let mut px = vec![9u8; 12 * 2];
        for i in [3, 7, 15, 19] {
            px[i] = 255;
        }
        px[11] = 77; // padding stays as it is
        fade_rgba(&mut px, 12, 2, 2, 0.88);
        assert_eq!([px[3], px[7], px[15], px[19]], [224; 4]);
        assert_eq!((px[0], px[11]), (9, 77));
        assert_eq!(ghost_hot_spot(240, 40), (16, 20));
        assert_eq!(ghost_hot_spot(64, 6), (8, 4));
        assert_eq!(ghost_hot_spot(10, 10), (4, 5));
    }

    #[test]
    fn unused_group_names_and_folds_are_forgotten() {
        let mut names = Map::new();
        names.insert("red".into(), json!("Work"));
        names.insert("green".into(), json!("Old"));
        let mut collapsed: HashSet<String> = ["blue".to_string(), "pink".to_string()].into();
        let used: HashSet<String> = ["red".to_string(), "blue".to_string()].into();
        assert_eq!(prune_groups(&mut names, &mut collapsed, &used), (true, true));
        assert_eq!(names.keys().collect::<Vec<_>>(), vec!["red"]);
        assert_eq!(collapsed, ["blue".to_string()].into());
        // nothing more to forget: nothing to save
        assert_eq!(prune_groups(&mut names, &mut collapsed, &used), (false, false));
    }

    #[test]
    fn page_keys_walk_shown_rows_and_stop_on_headers() {
        use NavItem::{Header as H, Tab as T};
        // a, [red: b, c] folded, d, [blue: e]
        let tabs = [("a", None, true), ("b", Some("red"), true), ("c", Some("red"), true), ("d", None, true), ("e", Some("blue"), true)];
        let red: HashSet<String> = ["red".to_string()].into();
        let items = shown_items(&tabs, &red, false, None);
        assert_eq!(items, vec![T("a".into()), H("red".into()), T("d".into()), H("blue".into()), T("e".into())]);
        // from a: the folded header, not its hidden tabs
        assert_eq!(step_item(&items, Some(&T("a".into())), 1), Some(H("red".into())));
        assert_eq!(step_item(&items, Some(&H("red".into())), 1), Some(T("d".into())));
        // round the ends
        assert_eq!(step_item(&items, Some(&T("e".into())), 1), Some(T("a".into())));
        assert_eq!(step_item(&items, Some(&T("a".into())), -1), Some(T("e".into())));
        assert_eq!(step_item(&items, None, -1), Some(T("e".into())));
        // a filter hides d and shows the folded tabs that match
        let tabs_f = [("a", None, false), ("b", Some("red"), true), ("c", Some("red"), false), ("d", None, false), ("e", Some("blue"), true)];
        let items = shown_items(&tabs_f, &red, true, None);
        assert_eq!(items, vec![H("red".into()), T("b".into()), H("blue".into()), T("e".into())]);
        // the shown tab stays a stop even when hidden
        let items = shown_items(&tabs, &red, false, Some("c"));
        assert_eq!(step_item(&items, Some(&T("c".into())), 1), Some(T("d".into())));
        assert!(step_item(&[], None, 1).is_none());
    }

    #[test]
    fn blocks_put_a_group_where_its_first_member_is() {
        let bl = blocks(&sample());
        assert_eq!(
            bl,
            vec![
                Block::Tab(0),
                Block::Group("red".into(), vec![1, 3]),
                Block::Tab(2),
                Block::Group("blue".into(), vec![4]),
            ]
        );
        assert_eq!(flatten(&bl), vec![0, 1, 3, 2, 4]);
    }

    #[test]
    fn move_group_swaps_whole_blocks() {
        let sl = sample();
        let o = move_group(&sl, "red", 1).unwrap();
        assert_eq!(ids(&reorder(&sl, &o)), ["a", "c", "b", "d", "e"]);
        let o = move_group(&sl, "red", -1).unwrap();
        assert_eq!(ids(&reorder(&sl, &o)), ["b", "d", "a", "c", "e"]);
        assert!(move_group(&sl, "blue", 1).is_none());
        assert!(move_group(&sl, "green", 1).is_none());
    }

    #[test]
    fn drop_group_lands_before_or_after_the_target_block() {
        let sl = sample();
        // blue dropped on the top half of "a"
        let o = drop_group(&sl, "blue", 0, true).unwrap();
        assert_eq!(ids(&reorder(&sl, &o)), ["e", "a", "b", "d", "c"]);
        // red dropped below "c"
        let o = drop_group(&sl, "red", 2, false).unwrap();
        assert_eq!(ids(&reorder(&sl, &o)), ["a", "c", "b", "d", "e"]);
        // on its own member: nothing
        assert!(drop_group(&sl, "red", 3, true).is_none());
    }

    #[test]
    fn move_session_follows_python() {
        let sl = sample(); // a, [red: b, d], c, [blue: e]
        let none = HashSet::new();
        // a loose tab joins an open group at its near edge
        let m = move_session(&sl, &none, 0, 1).unwrap();
        assert_eq!(ids(&m), ["a", "b", "d", "c", "e"]);
        assert_eq!(m[0].1.as_deref(), Some("red"));
        // ...but jumps a folded group whole
        let folded: HashSet<String> = ["red".to_string()].into_iter().collect();
        let m = move_session(&sl, &folded, 0, 1).unwrap();
        assert_eq!(ids(&m), ["b", "d", "a", "c", "e"]);
        assert_eq!(m[2].1, None);
        // inside a group: swap members
        let m = move_session(&sl, &none, 1, 1).unwrap();
        assert_eq!(ids(&m), ["a", "d", "b", "c", "e"]);
        // past the top edge: leave the group, sit above it
        let m = move_session(&sl, &none, 1, -1).unwrap();
        assert_eq!(ids(&m), ["a", "b", "d", "c", "e"]);
        assert_eq!(m[1].1, None);
        // past the bottom edge: sit below it
        let m = move_session(&sl, &none, 3, 1).unwrap();
        assert_eq!(ids(&m), ["a", "b", "d", "c", "e"]);
        assert_eq!(m[2].1, None);
        // a lone member leaves its group in place
        let m = move_session(&sl, &none, 4, 1).unwrap();
        assert_eq!(m[4].1, None);
        // the first loose tab cannot go up
        assert!(move_session(&sl, &none, 0, -1).is_none());
    }

    #[test]
    fn drop_zones_follow_python_quarters() {
        assert_eq!(drop_zone(1.0, 40.0), DropZone::Above);
        assert_eq!(drop_zone(20.0, 40.0), DropZone::Into);
        assert_eq!(drop_zone(39.0, 40.0), DropZone::Below);
    }

    #[test]
    fn tab_drops_follow_python_rules() {
        let sl = sample();
        // onto the red header: first member of red, red unfolds
        let d = drop_tab_on_header(&sl, 2, "red").unwrap();
        assert_eq!(ids(&d.slots), ["a", "c", "b", "d", "e"]);
        assert_eq!(d.slots[1].1.as_deref(), Some("red"));
        assert_eq!(d.unfold.as_deref(), Some("red"));
        // into a loose tab: both get a fresh colour
        let d = drop_tab_on_tab(&sl, 2, 0, DropZone::Into, |_| "green".into()).unwrap();
        assert_eq!(d.slots[0].1.as_deref(), Some("green"));
        assert_eq!(d.slots[2].1.as_deref(), Some("green"));
        // below a blue tab: moves there and joins blue
        let d = drop_tab_on_tab(&sl, 0, 4, DropZone::Below, |_| unreachable!()).unwrap();
        assert_eq!(ids(&d.slots), ["b", "c", "d", "e", "a"]);
        assert_eq!(d.slots[4].1.as_deref(), Some("blue"));
        // above a loose tab: leaves its group
        let d = drop_tab_on_tab(&sl, 1, 0, DropZone::Above, |_| unreachable!()).unwrap();
        assert_eq!(ids(&d.slots), ["b", "a", "c", "d", "e"]);
        assert_eq!(d.slots[0].1, None);
        assert_eq!(d.unfold, None);
    }

    #[test]
    fn marked_tabs_join_an_existing_colour_or_a_new_one() {
        let mut sl = sample();
        let marked: HashSet<String> = ["a", "d"].iter().map(|s| s.to_string()).collect();
        assert!(group_marked_slots(&mut sl, &marked));
        assert_eq!(sl[0].1.as_deref(), Some("red"));
        let mut sl = vec![s("x", None), s("y", None)];
        let marked: HashSet<String> = ["x", "y"].iter().map(|s| s.to_string()).collect();
        assert!(group_marked_slots(&mut sl, &marked));
        assert!(sl[0].1.is_some() && sl[0].1 == sl[1].1);
        assert!(!group_marked_slots(&mut sl, &HashSet::new()));
    }

    #[test]
    fn new_group_color_prefers_a_free_base_colour() {
        let used: HashSet<String> = BASE_GROUP_COLORS.iter().skip(1).map(|(c, _)| c.to_string()).collect();
        assert_eq!(new_group_color(&used), "red");
        let all_base: HashSet<String> = BASE_GROUP_COLORS.iter().map(|(c, _)| c.to_string()).collect();
        assert!(new_group_color(&all_base).starts_with("rgb"));
    }

    fn state() -> GroupState {
        let mut names = Map::new();
        names.insert("red".into(), json!("Work"));
        GroupState {
            slots: sample(),
            names,
            collapsed: ["red".to_string()].into_iter().collect(),
        }
    }

    #[test]
    fn group_op_checks_everything_first_like_python() {
        let mut st = state();
        let e = remote_group_op(&mut st, "nope", &json!({})).unwrap_err();
        assert_eq!(e.0, 404);
        let e = remote_group_op(&mut st, "green", &json!({ "name": "x" })).unwrap_err();
        assert_eq!((e.0, e.1["error"].as_str().unwrap()), (404, "no such group"));
        let long = "é".repeat(41);
        let e = remote_group_op(&mut st, "red", &json!({ "name": long, "ungroup": true })).unwrap_err();
        assert_eq!(e.0, 400);
        assert_eq!(st.slots, sample(), "nothing changed on a refused request");
        assert!(remote_group_op(&mut st, "red", &json!({ "name": "é".repeat(40) })).is_ok());
        let e = remote_group_op(&mut st, "red", &json!({ "color": "blue" })).unwrap_err();
        assert_eq!((e.0, e.1["error"].as_str().unwrap()), (409, "that colour has a group"));
        let e = remote_group_op(&mut st, "red", &json!({ "color": "mauve" })).unwrap_err();
        assert_eq!(e.0, 400);
    }

    #[test]
    fn group_op_recolors_renames_folds_and_moves() {
        let mut st = state();
        remote_group_op(&mut st, "red", &json!({ "color": "green", "name": "  Lab ", "collapsed": false, "delta": 1 }))
            .unwrap();
        assert_eq!(ids(&st.slots), ["a", "c", "b", "d", "e"]);
        assert_eq!(st.slots[2].1.as_deref(), Some("green"));
        assert_eq!(st.names.get("green"), Some(&json!("Lab")));
        assert!(!st.names.contains_key("red"));
        assert!(st.collapsed.is_empty());
        remote_group_op(&mut st, "green", &json!({ "collapsed": true, "name": "" })).unwrap();
        assert!(st.collapsed.contains("green"));
        assert!(!st.names.contains_key("green"));
        remote_group_op(&mut st, "green", &json!({ "ungroup": true })).unwrap();
        assert!(st.slots.iter().all(|s| s.1.as_deref() != Some("green")));
        assert!(st.collapsed.is_empty());
    }

    #[test]
    fn group_op_loose_makes_a_group_of_the_ungrouped_tabs() {
        let mut st = state();
        let e = remote_group_op(&mut st, "red", &json!({ "loose": true })).unwrap_err();
        assert_eq!(e.0, 409);
        remote_group_op(&mut st, "teal", &json!({ "loose": true, "name": "Rest" })).unwrap();
        assert_eq!(st.slots[0].1.as_deref(), Some("teal"));
        assert_eq!(st.slots[2].1.as_deref(), Some("teal"));
        assert_eq!(st.names.get("teal"), Some(&json!("Rest")));
        let e = remote_group_op(&mut st, "cyan", &json!({ "loose": true })).unwrap_err();
        assert_eq!((e.0, e.1["error"].as_str().unwrap()), (404, "no tabs without a group"));
    }
}

// ---- GTK: the sidebar rows themselves (Python `_make_sidebar_row`,
// `_make_group_header`, `_set_agent_status`) --------------------------

use crate::chrome::ffi;

/// The widgets of one tab row.
pub struct RowParts {
    pub row: *mut c_void,
    pub group_bar: *mut c_void,
    pub title: *mut c_void,
    pub sub: *mut c_void,
    /// The status glyph label; its play/pause image hangs off it as
    /// object data (see `set_agent_status`).
    pub glyph: *mut c_void,
    pub close: *mut c_void,
}

const STATUS_IMG_KEY: &std::ffi::CStr = c"tabit-status-img";

/// Python `_make_sidebar_row`: [group bar | icon | pin badge | title over
/// subtitle | status image | status glyph | close]. The activity dot is
/// the glyph label with the `activity` class (toasts.rs).
pub fn build_tab_row(label: &str, sub: &str, icon_name: &str, tooltip: &str) -> RowParts {
    use tabit_vte::gtk::*;
    unsafe {
        let row = gtk_list_box_row_new();
        ffi::gtk_widget_set_focus_on_click(row, 0);
        let bx = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let group_bar = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        gtk_widget_set_size_request(group_bar, 4, -1);
        add_class(group_bar, "group-bar");
        gtk_box_pack_start(bx, group_bar, 0, 0, 0);
        let icon = crate::chrome::session_icon(icon_name);
        gtk_box_pack_start(bx, icon, 0, 0, 0);
        let titles = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
        let title = gtk_label_new(cstr(label).as_ptr());
        gtk_label_set_ellipsize(title, 3);
        gtk_label_set_xalign(title, 0.0);
        gtk_box_pack_start(titles, title, 0, 0, 0);
        let subl = gtk_label_new(cstr(sub).as_ptr());
        gtk_label_set_ellipsize(subl, 2);
        gtk_label_set_xalign(subl, 0.0);
        add_class(subl, "session-sub");
        gtk_widget_set_no_show_all(subl, sub.is_empty() as c_int);
        gtk_box_pack_start(titles, subl, 0, 0, 0);
        gtk_box_pack_start(bx, titles, 1, 1, 0);
        let img = ffi::gtk_image_new();
        ffi::gtk_image_set_pixel_size(img, 15);
        add_class(img, "agent-status");
        gtk_widget_set_no_show_all(img, 1);
        gtk_box_pack_start(bx, img, 0, 0, 0);
        let glyph = gtk_label_new(cstr("").as_ptr());
        gtk_label_set_xalign(glyph, 0.5);
        add_class(glyph, "agent-status-glyph");
        gtk_widget_set_no_show_all(glyph, 1); // only one of image / glyph shows
        gtk_box_pack_start(bx, glyph, 0, 0, 0);
        ffi::g_object_set_data(glyph, STATUS_IMG_KEY.as_ptr(), img);
        let close = ffi::gtk_button_new_from_icon_name(c"window-close-symbolic".as_ptr(), ffi::GTK_ICON_SIZE_MENU);
        ffi::gtk_button_set_relief(close, ffi::GTK_RELIEF_NONE);
        ffi::gtk_widget_set_focus_on_click(close, 0);
        gtk_widget_set_can_focus(close, 0);
        add_class(close, "close");
        gtk_box_pack_start(bx, close, 0, 0, 0);
        gtk_container_add(row, bx);
        gtk_widget_set_tooltip_text(row, cstr(tooltip).as_ptr());
        RowParts { row, group_bar, title, sub: subl, glyph, close }
    }
}

/// Python `_AGENT_STATUS_ICONS` (first name the theme has wins).
fn status_icon_name(st: &str) -> &'static str {
    match st {
        "working" => "media-playback-start-symbolic",
        _ => "media-playback-pause-symbolic",
    }
}

/// Python `_AGENT_STATUS_GLYPHS`; `asleep` shows as exited, like Python's
/// sleep, which marks the tab exited.
pub fn status_glyph(st: &str) -> Option<&'static str> {
    Some(match st {
        "blocked" => "?",
        "ready" => "\u{2714}",
        "background" => "\u{21bb}",
        // replied, not seen yet, and work still runs (app.rs `glyph_status`)
        "background-unseen" => "\u{21bb}\u{2714}",
        "exited" | "done" | "asleep" => "\u{2715}",
        "unknown" => "\u{b7}",
        _ => return None,
    })
}

/// Python `tips` in `_set_agent_status`.
pub fn status_tip(st: &str) -> &'static str {
    tr(match st {
        "working" => "▶ Working",
        "idle" => "⏸ Idle — waiting for prompt",
        "blocked" => "? Needs input / approval",
        "ready" => "✓ Done — open tab to review",
        "background" => "↻ Replied — background work still running",
        "background-unseen" => "↻✔ Replied (not seen yet) — background work still running",
        "exited" | "done" | "asleep" => "✕ Process exited",
        _ => "Status unknown",
    })
}

/// The red dot of a tab that is recorded, where an AI tab has its status;
/// `path` is the log. None takes it away.
pub fn set_rec_dot(glyph: *mut c_void, path: Option<&str>) {
    use tabit_vte::gtk::*;
    set_agent_status(glyph, "");
    let Some(path) = path else { return };
    add_class(glyph, "rec");
    unsafe {
        gtk_label_set_text(glyph, cstr("\u{25cf}").as_ptr());
        gtk_widget_set_tooltip_text(glyph, cstr(&trf(format!("Recording to {path}"))).as_ptr());
        gtk_widget_set_no_show_all(glyph, 0);
        gtk_widget_show(glyph);
    }
}

/// Python `_set_agent_status`: play/pause as a themed image, the rest as
/// a bold glyph; only one of the two shows. `""` clears both.
pub fn set_agent_status(glyph: *mut c_void, st: &str) {
    use tabit_vte::gtk::*;
    const CLASSES: [&str; 11] =
        ["working", "blocked", "idle", "ready", "subagents", "done", "exited", "unknown", "asleep", "activity", "rec"];
    let img = unsafe { ffi::g_object_get_data(glyph, STATUS_IMG_KEY.as_ptr()) };
    for w in [glyph, img] {
        for c in CLASSES {
            remove_class(w, c);
        }
    }
    let css = match st {
        "background" | "background-unseen" => "subagents",
        "exited" | "done" | "asleep" => "done",
        s => s,
    };
    unsafe {
        if st.is_empty() {
            gtk_label_set_text(glyph, cstr("").as_ptr());
            gtk_widget_set_tooltip_text(glyph, std::ptr::null());
            gtk_widget_set_no_show_all(glyph, 1);
            gtk_widget_hide(glyph);
            if !img.is_null() {
                gtk_widget_hide(img);
            }
            return;
        }
        set_row_agent_tip(glyph, status_tip(st));
        if let Some(g) = status_glyph(st) {
            add_class(glyph, css);
            let markup = format!("<span font_weight=\"ultrabold\" size=\"large\">{g}</span>");
            ffi::gtk_label_set_markup(glyph, cstr(&markup).as_ptr());
            gtk_widget_set_tooltip_text(glyph, cstr(status_tip(st)).as_ptr());
            gtk_widget_set_no_show_all(glyph, 0);
            gtk_widget_show(glyph);
            if !img.is_null() {
                gtk_widget_hide(img);
            }
        } else if !img.is_null() {
            gtk_label_set_text(glyph, cstr("").as_ptr());
            gtk_widget_set_no_show_all(glyph, 1);
            gtk_widget_hide(glyph);
            add_class(img, css);
            gtk_image_set_from_icon_name(img, cstr(status_icon_name(st)).as_ptr(), ffi::GTK_ICON_SIZE_MENU);
            ffi::gtk_image_set_pixel_size(img, 15);
            gtk_widget_set_tooltip_text(img, cstr(status_tip(st)).as_ptr());
            gtk_widget_show(img);
        }
    }
}

/// Python `_set_row_agent_tip`: the row's tooltip ends in its status.
fn set_row_agent_tip(glyph: *mut c_void, tip: &str) {
    use tabit_vte::gtk::*;
    extern "C" {
        fn gtk_widget_get_tooltip_text(w: *mut c_void) -> *mut c_char;
        fn g_free(p: *mut c_void);
    }
    unsafe {
        let row = gtk_widget_get_parent(gtk_widget_get_parent(glyph));
        if row.is_null() {
            return;
        }
        let p = gtk_widget_get_tooltip_text(row);
        let cur = ptr_to_string(p);
        g_free(p as *mut c_void);
        let base = agent_at(&cur).map_or(cur.as_str(), |i| &cur[..i]);
        gtk_widget_set_tooltip_text(row, cstr(&format!("{base}{}", agent_line(tip))).as_ptr());
    }
}

/// The last line of a row's tooltip: what its AI does.
fn agent_line(tip: &str) -> String {
    if tabit_core::lang::is_chinese() { format!("\nAI\u{ff1a}{tip}") } else { format!("\nagent: {tip}") }
}

/// Where that line begins; the language may have changed since.
fn agent_at(tip: &str) -> Option<usize> {
    tip.find("\nagent:").or_else(|| tip.find("\nAI\u{ff1a}"))
}

/// A tab row's tooltip: its whole name, its folder, and a short command.
/// An AI's or a tmux tab's command is hundreds of letters and says nothing.
pub fn row_tip(saved: &crate::session::SavedTab) -> String {
    let mut lines = vec![saved.label.clone()];
    if !saved.cwd.is_empty() {
        lines.push(saved.cwd.clone());
    }
    let cmd = saved.argv.join(" ");
    if !saved.is_ai() && !cmd.is_empty() && cmd.len() <= 120 {
        lines.push(cmd);
    }
    lines.join("\n")
}

/// Put a new name into the row's tooltip; its status line stays.
pub fn set_row_tip(row: *mut c_void, tip: &str) {
    use tabit_vte::gtk::*;
    extern "C" {
        fn gtk_widget_get_tooltip_text(w: *mut c_void) -> *mut c_char;
        fn g_free(p: *mut c_void);
    }
    unsafe {
        let p = gtk_widget_get_tooltip_text(row);
        let cur = ptr_to_string(p);
        g_free(p as *mut c_void);
        let agent = agent_at(&cur).map(|i| &cur[i..]).unwrap_or("");
        gtk_widget_set_tooltip_text(row, cstr(&format!("{tip}{agent}")).as_ptr());
    }
}

/// Python's tip refresh in `_set_agent_status` (other work or servers run
/// now): the status glyph, its play/pause image and the row all say
/// `tip`. False when they did already.
pub(crate) fn set_agent_tip(glyph: *mut c_void, tip: &str) -> bool {
    use tabit_vte::gtk::*;
    extern "C" {
        fn gtk_widget_get_tooltip_text(w: *mut c_void) -> *mut c_char;
        fn g_free(p: *mut c_void);
    }
    unsafe {
        let p = gtk_widget_get_tooltip_text(glyph);
        let cur = ptr_to_string(p);
        g_free(p as *mut c_void);
        if cur == tip {
            return false;
        }
        let img = ffi::g_object_get_data(glyph, STATUS_IMG_KEY.as_ptr());
        gtk_widget_set_tooltip_text(glyph, cstr(tip).as_ptr());
        if !img.is_null() {
            gtk_widget_set_tooltip_text(img, cstr(tip).as_ptr());
        }
    }
    set_row_agent_tip(glyph, tip);
    true
}

thread_local! {
    /// The group header rows of the list as last built, by colour.
    static HEADERS: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
    /// What the header AI summaries show now (skip a redraw when same).
    static SUMMARY_SIG: RefCell<String> = const { RefCell::new(String::new()) };
}

const SUMMARY_KEY: &std::ffi::CStr = c"tabit-ai-summary";

/// One folded group's AI tabs: (status, tab names), statuses with tabs
/// only, in `toasts::ORDER`.
pub type GroupAiBuckets = Vec<(&'static str, Vec<String>)>;

/// Python `_refresh_ai_summaries` (`by_group`): the AI tabs of each folded
/// group by status. `tabs` is (group colour, status, name) per AI tab;
/// a status outside `toasts::ORDER` is not counted.
pub fn group_ai_buckets(tabs: &[(Option<&str>, &str, &str)], collapsed: &HashSet<String>) -> HashMap<String, GroupAiBuckets> {
    let mut out: HashMap<String, GroupAiBuckets> = HashMap::new();
    for st in crate::toasts::ORDER {
        for (color, s, name) in tabs {
            let Some(c) = color.filter(|c| collapsed.contains(*c)) else { continue };
            if *s != st {
                continue;
            }
            let b = out.entry(c.to_string()).or_default();
            match b.last_mut() {
                Some((last, names)) if *last == st => names.push(name.to_string()),
                _ => b.push((st, vec![name.to_string()])),
            }
        }
    }
    out
}

/// Python `_fill_group_header_ai_summaries`: the summary tooltip,
/// "Working×2: a, b · Idle×1: c" (four names per status).
pub fn group_ai_tip(buckets: &GroupAiBuckets) -> String {
    let colon = colon();
    buckets
        .iter()
        .map(|(st, names)| {
            let shown: Vec<&str> = names.iter().take(4).map(String::as_str).collect();
            format!("{}\u{d7}{}{colon}{}", crate::toasts::slot_tip(st), names.len(), shown.join(", "))
        })
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// Python `_fill_group_header_ai_summaries`: one slot's tooltip, its
/// status and up to eight of its tabs ("Working: a, b").
pub fn group_slot_tip(st: &str, names: &[String]) -> String {
    let shown: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
    format!("{}{}{}", crate::toasts::slot_tip(st), colon(), shown.join(", "))
}

/// What stands between a word and its list.
fn colon() -> &'static str {
    if tabit_core::lang::is_chinese() { "\u{ff1a}" } else { ": " }
}

impl TabitApp {
    /// Python `_fill_group_header_ai_summaries`: on each folded group's
    /// header, one slot per status with its count. UI only.
    pub(crate) fn refresh_group_ai_summaries(&self) {
        let tabs: Vec<(Option<&str>, &str, &str)> = self
            .tabs
            .iter()
            .filter(|t| t.saved.is_ai())
            .map(|t| (t.saved.color.as_deref(), t.last_status.as_str(), if t.saved.label.is_empty() { "?" } else { t.saved.label.as_str() }))
            .collect();
        let by_group = group_ai_buckets(&tabs, &self.collapsed_groups);
        let mut heads: Vec<(String, usize)> = HEADERS.with(|h| h.borrow().iter().map(|(c, r)| (c.clone(), *r)).collect());
        heads.sort();
        let sig = format!("{:?}", heads.iter().map(|(c, r)| (c, r, by_group.get(c))).collect::<Vec<_>>());
        if SUMMARY_SIG.with(|s| *s.borrow() == sig) {
            return;
        }
        SUMMARY_SIG.with(|s| *s.borrow_mut() = sig);
        for (color, row) in heads {
            let sum = unsafe { ffi::g_object_get_data(row as *mut c_void, SUMMARY_KEY.as_ptr()) };
            if sum.is_null() {
                continue;
            }
            tabit_vte::gtk::container_clear(sum);
            let buckets = by_group.get(&color).filter(|_| self.collapsed_groups.contains(&color));
            unsafe {
                use tabit_vte::gtk::*;
                let Some(b) = buckets.filter(|b| !b.is_empty()) else {
                    gtk_widget_set_no_show_all(sum, 1);
                    gtk_widget_hide(sum);
                    continue;
                };
                for (st, names) in b {
                    gtk_box_pack_start(sum, crate::toasts::slot_widget(st, names.len(), &group_slot_tip(st, names)), 0, 0, 0);
                }
                gtk_widget_set_tooltip_text(sum, cstr(&group_ai_tip(b)).as_ptr());
                gtk_widget_set_no_show_all(sum, 0);
                gtk_widget_show_all(sum);
            }
        }
    }
}

/// Drop the header rows of the last build (the list is being rebuilt).
pub fn forget_headers() {
    HEADERS.with(|h| h.borrow_mut().clear());
    SUMMARY_SIG.with(|s| s.borrow_mut().clear());
    let mut header_addrs = Vec::new();
    ROWS.with(|r| {
        let mut map = r.borrow_mut();
        map.retain(|&addr, k| {
            if matches!(k, RowKey::Header(_)) {
                header_addrs.push(addr);
                false
            } else {
                true
            }
        });
    });
    purge_dnd_addrs(&header_addrs);
}

/// The header row shown now for a group.
pub fn header_row_of(color: &str) -> Option<*mut c_void> {
    HEADERS.with(|h| h.borrow().get(color).map(|r| *r as *mut c_void))
}

/// Python `_make_group_header`: chevron, member count when folded, the
/// colour dot and the name in capitals. The row is selectable there too.
pub fn build_group_header(color: &str, name: &str, collapsed: bool, members: usize) -> *mut c_void {
    use tabit_vte::gtk::*;
    unsafe {
        let row = gtk_list_box_row_new();
        ffi::gtk_widget_set_focus_on_click(row, 0);
        add_class(row, "group-header");
        add_class(row, &format!("grp-{color}"));
        let bx = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let chev = gtk_label_new(cstr(if collapsed { "▶" } else { "▼" }).as_ptr());
        add_class(chev, "group-chevron");
        gtk_label_set_xalign(chev, 0.5);
        gtk_box_pack_start(bx, chev, 0, 0, 0);
        let count = gtk_label_new(cstr(&if collapsed { format!("({members})") } else { String::new() }).as_ptr());
        add_class(count, "group-count");
        ffi::gtk_widget_set_margin_end(count, 6);
        gtk_widget_set_no_show_all(count, (!collapsed) as c_int);
        gtk_box_pack_start(bx, count, 0, 0, 0);
        let dot = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 0);
        gtk_widget_set_size_request(dot, 9, 9);
        gtk_widget_set_valign(dot, 3); // GTK_ALIGN_CENTER
        add_class(dot, "group-dot");
        add_class(dot, &format!("grp-{color}"));
        gtk_box_pack_start(bx, dot, 0, 0, 0);
        let lbl = gtk_label_new(cstr(&name.to_uppercase()).as_ptr());
        gtk_label_set_xalign(lbl, 0.0);
        add_class(lbl, "group-name");
        gtk_box_pack_start(bx, lbl, 0, 0, 0);
        // Python's spacer: an empty row label, which also sets the height
        gtk_box_pack_start(bx, gtk_label_new(std::ptr::null()), 1, 1, 0);
        // AI status summary on the right, folded groups only; filled by
        // `refresh_group_ai_summaries`
        let sum = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 2);
        add_class(sum, "group-ai-summary");
        gtk_widget_set_halign(sum, 2); // GTK_ALIGN_END
        gtk_widget_set_no_show_all(sum, 1);
        gtk_box_pack_start(bx, sum, 0, 0, 0);
        ffi::g_object_set_data(row, SUMMARY_KEY.as_ptr(), sum);
        gtk_container_add(row, bx);
        gtk_widget_set_tooltip_text(
            row,
            cstr(if collapsed { tr("Click to expand") } else { tr("Click to collapse") }).as_ptr(),
        );
        HEADERS.with(|h| h.borrow_mut().insert(color.to_string(), row as usize));
        row
    }
}

#[cfg(test)]
mod row_look_tests {
    use super::*;

    #[test]
    fn a_rows_tooltip_says_name_and_folder_not_a_long_command() {
        let mut t = crate::ai_dialog::ai_tab("build", vec!["make".into(), "all".into()], "utilities-terminal", "/home/u/work", false);
        assert_eq!(row_tip(&t), "build\n/home/u/work\nmake all");
        t.argv = vec!["x".repeat(300)];
        assert_eq!(row_tip(&t), "build\n/home/u/work");
    }

    #[test]
    fn status_glyphs_and_tips_follow_python() {
        assert_eq!(status_glyph("ready"), Some("\u{2714}"));
        assert_eq!(status_glyph("exited"), Some("\u{2715}"));
        // an unseen reply beside background work: the ↻ and the ✔
        assert_eq!(status_glyph("background-unseen"), Some("\u{21bb}\u{2714}"));
        assert_eq!(status_glyph("working"), None);
        assert_eq!(status_glyph("idle"), None);
        assert_eq!(status_tip("idle"), "⏸ Idle — waiting for prompt");
        assert_eq!(status_icon_name("working"), "media-playback-start-symbolic");
    }

    #[test]
    fn group_ai_summary_counts_folded_groups_in_python_order() {
        let collapsed: HashSet<String> = ["red".to_string(), "blue".to_string()].into_iter().collect();
        let tabs = [
            (Some("red"), "idle", "a"),
            (Some("red"), "working", "b"),
            (Some("red"), "blocked", "c"),
            (Some("red"), "working", "d"),
            (Some("red"), "exited", "e"),
            (Some("green"), "ready", "f"),
            (None, "ready", "g"),
            (Some("blue"), "asleep", "h"),
        ];
        let by = group_ai_buckets(&tabs, &collapsed);
        let red = &by["red"];
        assert_eq!(
            red,
            &vec![
                ("blocked", vec!["c".to_string()]),
                ("working", vec!["b".to_string(), "d".to_string()]),
                ("idle", vec!["a".to_string()]),
            ]
        );
        // open group, loose tab, and a group with no counted status: no summary
        assert!(!by.contains_key("green"));
        assert!(!by.contains_key("blue"));
        assert_eq!(by.len(), 1);
        assert_eq!(group_ai_tip(red), "Needs input\u{d7}1: c \u{b7} Working\u{d7}2: b, d \u{b7} Idle\u{d7}1: a");
        let many = vec![("ready", (1..=6).map(|i| i.to_string()).collect())];
        assert_eq!(group_ai_tip(&many), "Done \u{2014} review\u{d7}6: 1, 2, 3, 4");
        // one slot's own tooltip names up to eight tabs (Python)
        let ten: Vec<String> = (1..=10).map(|i| i.to_string()).collect();
        assert_eq!(group_slot_tip("working", &ten), "Working: 1, 2, 3, 4, 5, 6, 7, 8");
        assert_eq!(group_slot_tip("blocked", &ten[..1]), "Needs input: 1");
    }

    #[test]
    fn forget_row_and_headers_clear_all_dnd_pointer_tables() {
        let tab_addr: usize = 0x1000;
        let hdr_addr: usize = 0x2000;
        ROWS.with(|r| {
            let mut m = r.borrow_mut();
            m.clear();
            m.insert(tab_addr, RowKey::Tab("t1".into()));
            m.insert(hdr_addr, RowKey::Header("red".into()));
        });
        HEADERS.with(|h| h.borrow_mut().insert("red".into(), hdr_addr));
        MARKED.with(|m| m.set(hdr_addr));
        PRESS_ROW.with(|p| p.set(hdr_addr));
        DRAGGED.with(|d| *d.borrow_mut() = Some((RowKey::Header("red".into()), hdr_addr)));

        forget_headers();
        assert!(key_of(hdr_addr).is_none());
        assert!(header_row_of("red").is_none());
        assert_eq!(MARKED.with(|m| m.get()), 0);
        assert_eq!(PRESS_ROW.with(|p| p.get()), 0);
        assert!(!drag_active());
        assert!(key_of(tab_addr).is_some());

        MARKED.with(|m| m.set(tab_addr));
        PRESS_ROW.with(|p| p.set(tab_addr));
        DRAGGED.with(|d| *d.borrow_mut() = Some((RowKey::Tab("t1".into()), tab_addr)));

        forget_row(tab_addr as *mut c_void);
        assert!(key_of(tab_addr).is_none());
        assert_eq!(MARKED.with(|m| m.get()), 0);
        assert_eq!(PRESS_ROW.with(|p| p.get()), 0);
        assert!(!drag_active());
    }
}

/// Python `_group_color_label`: "Teal", or "#68F8C8" for an rgb colour.
pub fn group_color_label(color: &str) -> String {
    crate::theme::group_shown(color, None)
}

/// Python's "Group color" submenu: None, the 13 named colours, the rgb
/// colours in use, then "More colors (N)" with the rest. The current
/// colour has a ✓; one in use says so.
pub fn append_group_color_menu(
    menu: *mut c_void,
    id: &str,
    cur: Option<&str>,
    used: &HashSet<String>,
    names: &Map<String, Value>,
) {
    use tabit_vte::gtk::gtk_menu_item_new_with_label;
    extern "C" {
        fn gtk_menu_item_set_submenu(item: *mut c_void, sub: *mut c_void);
    }
    let sub = unsafe { gtk_menu_new() };
    let add = |target: *mut c_void, color: Option<&str>| {
        let label = match color {
            None => if cur.is_none() { format!("✓ {}", tr("None")) } else { tr("None").to_string() },
            Some(c) => {
                let base = group_color_label(c);
                let mut l = base.clone();
                if let Some(g) = names.get(c).and_then(|v| v.as_str()).filter(|g| !g.is_empty() && g.to_lowercase() != base.to_lowercase()) {
                    l = format!("{base} ({g})");
                }
                if used.contains(c) {
                    l.push_str(&format!("  {}", tr("[In use]")));
                }
                if cur == Some(c) {
                    l = format!("✓ {l}");
                }
                l
            }
        };
        let it = unsafe { gtk_menu_item_new_with_label(cstr(&label).as_ptr()) };
        if let Some(c) = color {
            add_class(it, "grp-menu-item");
            add_class(it, &format!("grp-{c}"));
        }
        unsafe { gtk_menu_shell_append(target, it) };
        let (id, color) = (id.to_string(), color.map(str::to_string));
        connect_void(it, "activate", move || {
            if let Some(app) = crate::chrome::app_rc() {
                if let Ok(mut m) = app.try_borrow_mut() {
                    if let Some(c) = &color {
                        if m.collapsed_groups.remove(c) {
                            m.save_state_soon();
                        }
                    }
                    m.set_tab_group_color(&id, color.clone(), None);
                }
            }
        });
    };
    add(sub, None);
    for (c, _) in BASE_GROUP_COLORS {
        add(sub, Some(c));
    }
    let rgb: Vec<&String> = all_group_colors().iter().map(|(c, _)| c).filter(|c| c.starts_with("rgb")).collect();
    let mut more = Vec::new();
    for c in rgb {
        if used.contains(c) || cur == Some(c.as_str()) {
            add(sub, Some(c));
        } else {
            more.push(c);
        }
    }
    if !more.is_empty() {
        let mi = unsafe { gtk_menu_item_new_with_label(cstr(&trf(format!("More colors ({})", more.len()))).as_ptr()) };
        let msub = unsafe { gtk_menu_new() };
        for c in more {
            add(msub, Some(c));
        }
        unsafe {
            gtk_menu_item_set_submenu(mi, msub);
            gtk_menu_shell_append(sub, mi);
        }
    }
    let root = unsafe { gtk_menu_item_new_with_label(cstr(tr("Group color")).as_ptr()) };
    unsafe {
        gtk_menu_item_set_submenu(root, sub);
        gtk_menu_shell_append(menu, root);
    }
}
