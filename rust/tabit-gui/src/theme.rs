//! Exact theme schemes, 77 group colors (13 classic + 64 6-bit RGB),
//! and GTK3 CSS generator matching `tabit.py`.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct ThemeScheme {
    pub key: &'static str,
    pub name: &'static str,
    pub bg: &'static str,
    pub fg: &'static str,
    pub sidebar_bg: &'static str,
    pub border: &'static str,
    pub accent: &'static str,
    pub selection: &'static str,
    pub hover: &'static str,
    pub text: &'static str,
    pub subtext: &'static str,
    pub slider_bg: &'static str,
    pub slider_hover: &'static str,
    pub slider_active: &'static str,
    pub adder_bg: &'static str,
    pub palette: [&'static str; 16],
}

pub const SCHEMES: &[ThemeScheme] = &[
    ThemeScheme {
        key: "tokyo-night",
        name: "Tokyo Night",
        bg: "#101016",
        fg: "#c0c5d0",
        sidebar_bg: "#15151c",
        border: "#2c2c38",
        accent: "#7aa2f7",
        selection: "rgba(122,162,247,0.18)",
        hover: "rgba(255,255,255,0.11)",
        text: "#d5d5df",
        subtext: "#7a7a88",
        slider_bg: "#565f89",
        slider_hover: "#7aa2f7",
        slider_active: "#89b4ff",
        adder_bg: "#0e0e14",
        palette: [
            "#15151c", "#f7768e", "#9ece6a", "#e0af68", "#89dceb", "#bb9af7", "#7dcfff", "#c0caf5",
            "#565f89", "#f7768e", "#9ece6a", "#e0af68", "#89dceb", "#bb9af7", "#7dcfff", "#c0caf5",
        ],
    },
    ThemeScheme {
        key: "catppuccin-mocha",
        name: "Catppuccin Mocha",
        bg: "#1e1e2e",
        fg: "#cdd6f4",
        sidebar_bg: "#181825",
        border: "#313244",
        accent: "#89b4fa",
        selection: "rgba(137,180,250,0.18)",
        hover: "rgba(255,255,255,0.11)",
        text: "#cdd6f4",
        subtext: "#a6adc8",
        slider_bg: "#45475a",
        slider_hover: "#89b4fa",
        slider_active: "#b4befe",
        adder_bg: "#11111b",
        palette: [
            "#45475a", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#cba6f7", "#94e2d5", "#bac2de",
            "#585b70", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#cba6f7", "#94e2d5", "#a6adc8",
        ],
    },
    ThemeScheme {
        key: "gruvbox-dark",
        name: "Gruvbox Dark",
        bg: "#282828",
        fg: "#ebdbb2",
        sidebar_bg: "#1d2021",
        border: "#3c3836",
        accent: "#fe8019",
        selection: "rgba(254,128,25,0.18)",
        hover: "rgba(255,255,255,0.11)",
        text: "#ebdbb2",
        subtext: "#a89984",
        slider_bg: "#504945",
        slider_hover: "#fe8019",
        slider_active: "#fabd2f",
        adder_bg: "#141617",
        palette: [
            "#282828", "#cc241d", "#98971a", "#d79921", "#458588", "#b16286", "#689d6a", "#a89984",
            "#928374", "#fb4934", "#b8bb26", "#fabd2f", "#83a598", "#d3869b", "#8ec07c", "#ebdbb2",
        ],
    },
    ThemeScheme {
        key: "nord",
        name: "Nord",
        bg: "#2e3440",
        fg: "#eceff4",
        sidebar_bg: "#242933",
        border: "#3b4252",
        accent: "#88c0d0",
        selection: "rgba(136,192,208,0.18)",
        hover: "rgba(255,255,255,0.11)",
        text: "#eceff4",
        subtext: "#d8dee9",
        slider_bg: "#4c566a",
        slider_hover: "#88c0d0",
        slider_active: "#81a1c1",
        adder_bg: "#1d212a",
        palette: [
            "#3b4252", "#bf616a", "#a3be8c", "#ebcb8b", "#81a1c1", "#b48ead", "#88c0d0", "#e5e9f0",
            "#4c566a", "#bf616a", "#a3be8c", "#ebcb8b", "#81a1c1", "#b48ead", "#8fbcbb", "#eceff4",
        ],
    },
    ThemeScheme {
        key: "one-dark",
        name: "One Dark",
        bg: "#21252b",
        fg: "#abb2bf",
        sidebar_bg: "#1e2227",
        border: "#181a1f",
        accent: "#61afef",
        selection: "rgba(97,175,239,0.18)",
        hover: "rgba(255,255,255,0.11)",
        text: "#abb2bf",
        subtext: "#5c6370",
        slider_bg: "#3e4451",
        slider_hover: "#61afef",
        slider_active: "#528bff",
        adder_bg: "#181a1f",
        palette: [
            "#1e2227", "#e06c75", "#98c379", "#d19a66", "#61afef", "#c678dd", "#56b6c2", "#abb2bf",
            "#5c6370", "#e06c75", "#98c379", "#d19a66", "#61afef", "#c678dd", "#56b6c2", "#ffffff",
        ],
    },
    ThemeScheme {
        key: "solarized-dark",
        name: "Solarized Dark",
        bg: "#002b36",
        fg: "#839496",
        sidebar_bg: "#00212b",
        border: "#073642",
        accent: "#268bd2",
        selection: "rgba(38,139,210,0.18)",
        hover: "rgba(255,255,255,0.11)",
        text: "#839496",
        subtext: "#586e75",
        slider_bg: "#073642",
        slider_hover: "#268bd2",
        slider_active: "#2aa198",
        adder_bg: "#001b22",
        palette: [
            "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
            "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ],
    },
];

pub const BASE_GROUP_COLORS: &[(&str, &str)] = &[
    ("red", "#f7768e"),
    ("orange", "#ff9e64"),
    ("yellow", "#e0af68"),
    ("green", "#9ece6a"),
    ("teal", "#1abc9c"),
    ("cyan", "#7dcfff"),
    ("blue", "#7aa2f7"),
    ("indigo", "#c0caf5"),
    ("purple", "#9d7cd8"),
    ("pink", "#f38ba8"),
    ("gray", "#a9b1d6"),
    ("white", "#ffffff"),
    ("brown", "#d19a66"),
];

pub fn get_theme(key: &str) -> &'static ThemeScheme {
    SCHEMES
        .iter()
        .find(|s| s.key == key)
        .unwrap_or(&SCHEMES[0])
}

/// Ordered 77 group color `(name, hex)` entries (13 classic + 64 `rgbXYZ`).
pub fn all_group_colors() -> &'static Vec<(String, String)> {
    static ALL: OnceLock<Vec<(String, String)>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut out = Vec::with_capacity(77);
        for (name, hex) in BASE_GROUP_COLORS {
            out.push(((*name).to_string(), (*hex).to_string()));
        }
        let levels = [0x68u8, 0x98, 0xC8, 0xF8];
        for (ri, &r) in levels.iter().enumerate() {
            for (gi, &g) in levels.iter().enumerate() {
                for (bi, &b) in levels.iter().enumerate() {
                    out.push((format!("rgb{ri}{gi}{bi}"), format!("#{r:02x}{g:02x}{b:02x}")));
                }
            }
        }
        out
    })
}

pub fn group_hex_map() -> &'static HashMap<String, String> {
    static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();
    MAP.get_or_init(|| all_group_colors().iter().cloned().collect())
}

pub fn group_label(color: &str, custom_names: Option<&Value>) -> String {
    if color.is_empty() {
        return String::new();
    }
    if let Some(custom) = custom_names
        .and_then(|v| v.as_object())
        .and_then(|m| m.get(color))
        .and_then(|v| v.as_str())
    {
        if !custom.trim().is_empty() {
            return custom.to_string();
        }
    }
    if color.starts_with("rgb") {
        if let Some(hx) = group_hex_map().get(color) {
            return hx.to_ascii_uppercase();
        }
    }
    let mut chars = color.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn parse_rgb_hex(hx: &str) -> (u8, u8, u8) {
    if hx.len() == 7 && hx.starts_with('#') {
        let r = u8::from_str_radix(&hx[1..3], 16).unwrap_or(180);
        let g = u8::from_str_radix(&hx[3..5], 16).unwrap_or(180);
        let b = u8::from_str_radix(&hx[5..7], 16).unwrap_or(180);
        (r, g, b)
    } else {
        (180, 180, 180)
    }
}

pub fn build_theme_css(theme_key: &str, ui_font_size: i32) -> String {
    let s = get_theme(theme_key);
    let ui_sz = ui_font_size.clamp(6, 24);
    let sz_sub = (ui_sz - 2).max(6);
    let sz_btn = (ui_sz - 1).max(7);

    let mut grp_bar_css = String::new();
    let mut grp_hdr_css = String::new();
    let mut grp_dot_css = String::new();

    for (name, hx) in all_group_colors() {
        let (r, g, b) = parse_rgb_hex(hx);
        let lum = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
        let text_hx = if lum < 130.0 {
            let tr = (r as f64 + (255.0 - r as f64) * 0.35).min(255.0) as u8;
            let tg = (g as f64 + (255.0 - g as f64) * 0.35).min(255.0) as u8;
            let tb = (b as f64 + (255.0 - b as f64) * 0.35).min(255.0) as u8;
            format!("#{tr:02x}{tg:02x}{tb:02x}")
        } else {
            hx.clone()
        };
        grp_bar_css.push_str(&format!(".group-bar.grp-{name} {{ background-color: {hx}; }}\n"));
        grp_hdr_css.push_str(&format!(
            ".sidebar row.group-header.grp-{name} {{ background: rgba({r}, {g}, {b}, 0.08); }}\n\
             .sidebar row.group-header.grp-{name}:hover {{ background: rgba({r}, {g}, {b}, 0.15); }}\n\
             .sidebar row.group-header.grp-{name} .group-name,\n\
             .sidebar row.group-header.grp-{name} .group-chevron,\n\
             .sidebar row.group-header.grp-{name} .group-count {{ color: {text_hx}; }}\n"
        ));
        grp_dot_css.push_str(&format!(".group-dot.grp-{name} {{ background-color: {hx}; }}\n"));
    }

    format!(
        ".sidebar {{ background-color: {sidebar_bg}; border-right: 1px solid {border}; }}\n\
         .sidebar list {{ background: transparent; }}\n\
         .sidebar list:focus, .sidebar row:focus, .sidebar row:selected:focus {{ outline: none; box-shadow: none; }}\n\
         .sidebar row {{ border-radius: 6px; border-left: 3px solid transparent; padding: 4px 6px 4px 4px; color: {text}; }}\n\
         .sidebar row label {{ font-size: {ui_sz}pt; }}\n\
         .sidebar row:hover {{ background: {hover}; }}\n\
         .sidebar row:selected {{ background: {selection}; border-left-color: {accent}; color: #ffffff; }}\n\
         .sidebar row.dead label {{ color: {subtext}; }}\n\
         .group-bar {{ background-color: transparent; border-radius: 2px; }}\n\
         {grp_bar_css}\n\
         .sidebar row.group-header {{ border-radius: 6px; padding: 4px 6px 4px 4px; margin-bottom: 2px; }}\n\
         .sidebar row.group-header .group-name,\n\
         .sidebar row.group-header .group-chevron,\n\
         .sidebar row.group-header .group-count {{ font-size: {sz_sub}pt; font-weight: 600; }}\n\
         {grp_hdr_css}\n\
         .sidebar row:selected label,\n\
         .sidebar row:selected .group-chevron,\n\
         .sidebar row:selected .group-count {{ color: #ffffff; }}\n\
         .group-dot {{ border-radius: 50%; }}\n\
         {grp_dot_css}\n\
         .sidebar row .close {{ opacity: 0; }}\n\
         .sidebar row:hover .close, .sidebar row:selected .close {{ opacity: 1; }}\n\
         .sidebar button {{ background: transparent; border: none; border-radius: 6px; padding: 3px 6px; color: {subtext}; }}\n\
         .sidebar button:hover {{ color: #ffffff; background: {hover}; }}\n\
         .session-sub {{ color: {subtext}; font-size: {sz_sub}pt; }}\n\
         .agent-status.working, .agent-status-glyph.working {{ color: #7aa2f7; }}\n\
         .agent-status.blocked, .agent-status-glyph.blocked {{ color: #f7768e; }}\n\
         .agent-status.idle, .agent-status-glyph.idle {{ color: #9ece6a; }}\n\
         .agent-status.ready, .agent-status-glyph.ready {{ color: #e0af68; }}\n\
         .agent-status.subagents, .agent-status-glyph.subagents {{ color: #bb9af7; }}\n\
         .agent-status.done, .agent-status.exited, .agent-status-glyph.done, .agent-status-glyph.exited {{ color: #a9b1d6; }}\n\
         .agent-status.unknown, .agent-status-glyph.unknown {{ color: {subtext}; }}\n\
         .adder {{ background-color: {adder_bg}; border-top: 1px solid {border}; padding-top: 4px; }}\n\
         .adder button {{ padding: 4px 8px; font-size: {sz_btn}pt; color: {subtext}; }}\n\
         .adder button:hover {{ color: #ffffff; background: {hover}; }}\n\
         .section {{ color: {subtext}; font-size: {sz_sub}pt; font-weight: 600; padding: 10px 8px 3px 8px; }}\n\
         .note-tools, .cmd-bar, .find-bar {{ background-color: {sidebar_bg}; border-top: 1px solid {border}; padding: 4px 6px; }}\n\
         .pane-frame {{ border: none; box-shadow: inset 0 0 0 1px transparent; }}\n\
         .pane-frame.pane-split {{ box-shadow: inset 0 0 0 1px {border}; }}\n\
         .pane-frame.pane-focused {{ box-shadow: inset 0 0 0 1px {accent}; }}\n\
         paned.content-split > separator {{ min-width: 6px; background-color: {border}; }}\n\
         paned.content-split > separator:hover {{ background-color: {accent}; }}\n\
         scrollbar slider {{ background-color: {slider_bg}; min-width: 6px; border-radius: 3px; }}\n\
         scrollbar slider:hover {{ background-color: {slider_hover}; }}\n\
         scrollbar slider:active {{ background-color: {slider_active}; }}\n\
         scrollbar, scrollbar trough {{ background-color: {bg}; }}\n",
        sidebar_bg = s.sidebar_bg,
        border = s.border,
        text = s.text,
        hover = s.hover,
        selection = s.selection,
        accent = s.accent,
        subtext = s.subtext,
        adder_bg = s.adder_bg,
        slider_bg = s.slider_bg,
        slider_hover = s.slider_hover,
        slider_active = s.slider_active,
        bg = s.bg,
    )
}
