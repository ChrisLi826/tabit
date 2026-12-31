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
        hover: "rgba(255,255,255,0.05)",
        text: "#d5d5df",
        subtext: "#7e7e8b",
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
        hover: "rgba(255,255,255,0.05)",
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
        hover: "rgba(255,255,255,0.05)",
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
        hover: "rgba(255,255,255,0.05)",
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
        hover: "rgba(255,255,255,0.05)",
        text: "#abb2bf",
        subtext: "#828996",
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
        hover: "rgba(255,255,255,0.05)",
        text: "#839496",
        subtext: "#75888b",
        slider_bg: "#073642",
        slider_hover: "#268bd2",
        slider_active: "#2aa198",
        adder_bg: "#001b22",
        palette: [
            "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
            "#002b36", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ],
    },
    ThemeScheme {
        key: "light",
        name: "Light",
        bg: "#ffffff",
        fg: "#1f2328",
        sidebar_bg: "#f3f4f6",
        border: "#d0d7de",
        accent: "#0969da",
        selection: "rgba(9,105,218,0.14)",
        hover: "rgba(0,0,0,0.04)",
        text: "#1f2328",
        subtext: "#68717b",
        slider_bg: "#c4cad1",
        slider_hover: "#8c959f",
        slider_active: "#6e7781",
        adder_bg: "#eaeef2",
        palette: [
            "#24292f", "#cf222e", "#116329", "#9a6700", "#0969da", "#8250df", "#1b7c83", "#6e7781",
            "#57606a", "#a40e26", "#1a7f37", "#633c01", "#218bff", "#a475f9", "#3192aa", "#8c959f",
        ],
    },
];

impl ThemeScheme {
    /// A light background: dark text, darker status and group colours,
    /// and GTK's light widgets.
    pub fn is_light(&self) -> bool {
        let (r, g, b) = parse_rgb_hex(self.bg);
        0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64 > 160.0
    }
}

/// A status colour for Pango markup: as it is on a dark tabit theme, its
/// darker twin from `LIGHT_SWAPS` on a light one.
pub fn ink(hex: &'static str) -> &'static str {
    if crate::chrome::ui_dark() {
        return hex;
    }
    LIGHT_SWAPS.iter().find(|(a, _)| *a == hex).map(|(_, b)| *b).unwrap_or(hex)
}

/// On a light theme the dark themes' pale status and icon colours turn
/// into darker ones of the same hue, so they read on white.
const LIGHT_SWAPS: &[(&str, &str)] = &[
    ("#7aa2f7", "#0969da"),
    ("#f7768e", "#cf222e"),
    ("#9ece6a", "#1a7f37"),
    ("#e0af68", "#9a6700"),
    ("#bb9af7", "#8250df"),
    ("#a9b1d6", "#57606a"),
    ("#7dcfff", "#0a7ea4"),
    ("#73daca", "#1b7c83"),
    ("rgba(255, 255, 255, 0.12)", "rgba(0, 0, 0, 0.08)"),
    ("rgba(255, 255, 255, 0.4)", "rgba(0, 0, 0, 0.35)"),
    ("rgba(0, 0, 0, 0.72)", "rgba(31, 35, 40, 0.18)"),
    ("rgba(0, 0, 0, 0.6)", "rgba(31, 35, 40, 0.12)"),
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

/// The same for the eye: a colour without a name of its own says which one it
/// is in the language that was picked. Not for what the pages and the AIs get.
pub fn group_shown(color: &str, custom_names: Option<&Value>) -> String {
    let (name, plain) = (group_label(color, custom_names), group_label(color, None));
    if name == plain { tabit_core::lang::trf(plain) } else { name }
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

/// Python `get_theme_css` body, copied rule for rule (`{key}` fills in,
/// `{{` / `}}` are literal braces, as in the Python f-string).
const PY_CSS: &str = r#".sidebar {{ background-color: {sidebar_bg}; border-right: 1px solid {border}; }}
.sidebar.sidebar-on-right {{
    border-right: none;
    border-left: 1px solid {border};
}}
.sidebar list {{ background: transparent; }}
/* kill GTK/Yaru focus ring (often orange) on click; keep :selected style */
.sidebar list:focus,
.sidebar list:focus-within,
.sidebar row:focus,
.sidebar row:focus-within,
.sidebar row:selected:focus,
.sidebar eventbox:focus {{
    outline: none;
    outline-width: 0;
    outline-offset: 0;
    -gtk-outline-radius: 0;
    box-shadow: none;
}}
.sidebar row {{ border-radius: 6px; border-left: 3px solid transparent;
               padding: 4px 6px 4px 4px; color: {text};
               outline: none; outline-width: 0; }}
.sidebar row label {{ font-size: {ui_sz}pt; }}
.sidebar row:hover {{ background: {hover}; }}
.sidebar row:selected {{ background: {selection};
                        border-left-color: {accent}; color: {strong};
                        outline: none; box-shadow: none; }}
.sidebar row.dead label {{ color: {subtext}; }}
.sidebar row.dragging {{ opacity: 0.35; }}
.sidebar row.drop-into {{ box-shadow: inset 0 0 0 2px {accent}; }}
.sidebar row.drop-above {{ box-shadow: inset 0 3px 0 0 {accent}; }}
.sidebar row.drop-below {{ box-shadow: inset 0 -3px 0 0 {accent}; }}
.sidebar row.marked {{ box-shadow: inset 0 0 0 2px {accent}; }}
.drag-ghost {{
    background-color: {sidebar_bg};
    border: 1px solid {accent};
    border-radius: 6px;
    padding: 4px 10px 4px 4px;
    opacity: 0.92;
}}
.drag-ghost label {{ font-size: {ui_sz}pt; color: {text}; }}
.group-bar {{ background-color: transparent; border-radius: 2px; }}
{grp_bar_css}
.sidebar row.group-header {{ border-radius: 6px; padding: 4px 6px 4px 4px; margin-bottom: 2px; }}
/* Only name/chevron/count use group tint — never AI status glyphs/numbers */
.sidebar row.group-header .group-name,
.sidebar row.group-header .group-chevron,
.sidebar row.group-header .group-count {{ font-size: {sz_sub}pt; font-weight: 600; }}

{grp_hdr_css}

/* Selected row: title chrome → white; agent status keeps status colors below */
.sidebar row:selected label,
.sidebar row:selected .group-chevron,
.sidebar row:selected .group-count,
.sidebar row:selected.group-header .group-name,
.sidebar row:selected.group-header .group-chevron,
.sidebar row:selected.group-header .group-count {{
    color: {strong};
}}
.group-dot {{ border-radius: 50%; }}
{grp_dot_css}
.sidebar row .close {{ opacity: 0; }}
.sidebar row:hover .close, .sidebar row:selected .close {{ opacity: 1; }}
.sidebar button {{ background: transparent; border: none; border-radius: 6px;
                  padding: 3px 6px; color: {subtext}; }}
.sidebar button:hover {{ color: {strong}; background: {hover}; }}
.ic-shell   {{ color: #9ece6a; }}
.ic-serial  {{ color: #7dcfff; }}
.ic-note    {{ color: #e0af68; }}
.ic-command {{ color: #f7768e; }}
.ic-tmux    {{ color: #bb9af7; }}
.ic-connect {{ color: #73daca; }}
.session-sub {{ color: {subtext}; font-size: {sz_sub}pt; }}
.activity {{ color: {accent}; font-size: {sz_sub}pt; }}
/* herdr-like agent state icons on AI tabs (screen-heuristic) */
.agent-status {{ margin-left: 2px; -gtk-icon-style: symbolic; }}
/* bold glyphs for ? / check / cross — match play/pause visual weight */
.agent-status-glyph {{
    margin-left: 2px;
    font-size: 12pt;
    font-weight: 800;
    min-width: 1.1em;
}}
/* Status palette — same on tab rows, peeks, and group-header aggregates.
   High specificity so group tint / :selected white do not override. */
.agent-status.working, .agent-status-glyph.working,
.sidebar row .agent-status.working, .sidebar row .agent-status-glyph.working,
.sidebar row:selected .agent-status.working,
.sidebar row:selected .agent-status-glyph.working,
.sidebar row.group-header .agent-status.working,
.sidebar row.group-header .agent-status-glyph.working,
.sidebar row:selected.group-header .agent-status.working,
.sidebar row:selected.group-header .agent-status-glyph.working,
.ai-peek .agent-status.working, .ai-peek .agent-status-glyph.working {{
    color: #7aa2f7;
}}
.agent-status.blocked, .agent-status-glyph.blocked,
.sidebar row .agent-status.blocked, .sidebar row .agent-status-glyph.blocked,
.sidebar row:selected .agent-status.blocked,
.sidebar row:selected .agent-status-glyph.blocked,
.sidebar row.group-header .agent-status.blocked,
.sidebar row.group-header .agent-status-glyph.blocked,
.sidebar row:selected.group-header .agent-status.blocked,
.sidebar row:selected.group-header .agent-status-glyph.blocked,
.ai-peek .agent-status.blocked, .ai-peek .agent-status-glyph.blocked {{
    color: #f7768e;
}}
/* a tab that is recorded (reclog.rs) */
.agent-status-glyph.rec,
.sidebar row .agent-status-glyph.rec,
.sidebar row:selected .agent-status-glyph.rec {{
    color: #f7768e;
}}
.agent-status.idle, .agent-status-glyph.idle,
.sidebar row .agent-status.idle, .sidebar row .agent-status-glyph.idle,
.sidebar row:selected .agent-status.idle,
.sidebar row:selected .agent-status-glyph.idle,
.sidebar row.group-header .agent-status.idle,
.sidebar row.group-header .agent-status-glyph.idle,
.sidebar row:selected.group-header .agent-status.idle,
.sidebar row:selected.group-header .agent-status-glyph.idle,
.ai-peek .agent-status.idle, .ai-peek .agent-status-glyph.idle {{
    color: #9ece6a;
}}
.agent-status.ready, .agent-status-glyph.ready,
.sidebar row .agent-status.ready, .sidebar row .agent-status-glyph.ready,
.sidebar row:selected .agent-status.ready,
.sidebar row:selected .agent-status-glyph.ready,
.sidebar row.group-header .agent-status.ready,
.sidebar row.group-header .agent-status-glyph.ready,
.sidebar row:selected.group-header .agent-status.ready,
.sidebar row:selected.group-header .agent-status-glyph.ready,
.ai-peek .agent-status.ready, .ai-peek .agent-status-glyph.ready {{
    color: #e0af68;
}}
.agent-status.subagents, .agent-status-glyph.subagents,
.sidebar row .agent-status.subagents, .sidebar row .agent-status-glyph.subagents,
.sidebar row:selected .agent-status.subagents,
.sidebar row:selected .agent-status-glyph.subagents,
.sidebar row.group-header .agent-status.subagents,
.sidebar row.group-header .agent-status-glyph.subagents,
.sidebar row:selected.group-header .agent-status.subagents,
.sidebar row:selected.group-header .agent-status-glyph.subagents,
.ai-peek .agent-status.subagents, .ai-peek .agent-status-glyph.subagents {{
    color: #bb9af7;
}}
.agent-status.done, .agent-status-glyph.done,
.agent-status.exited, .agent-status-glyph.exited,
.sidebar row .agent-status.done, .sidebar row .agent-status-glyph.done,
.sidebar row .agent-status.exited, .sidebar row .agent-status-glyph.exited {{
    color: #a9b1d6;
}}
.agent-status.unknown, .agent-status-glyph.unknown {{ color: {subtext}; }}
/* off-viewport AI peeks (overlay) + collapsed group header aggregates.
   Right-aligned like per-tab agent status icons. */
/* In-app notification popups, stacked at the foot of the tab list. Shaped like the
   tab row they are about -- the group's own colour bar, the same status
   glyph -- so one reads as the tab list leaning out over the terminal
   rather than as a second widget with a vocabulary of its own. The surface
   is the sidebar's for the same reason; the shadow is what lifts it off a
   terminal whose background is nearly the same tone. */
.ai-toast {{
    background-color: {sidebar_bg};
    border: 1px solid {border};
    border-radius: 6px;
    padding: 6px;
    min-width: 260px;
    box-shadow: 0 8px 28px rgba(0, 0, 0, 0.72);
}}
/* The tinted hover goes on the button inside, which is painted over the
   card's own opaque surface -- on the card itself an rgba() tint would
   let the terminal text underneath show through. */
.ai-toast-open {{
    padding: 0;
    min-width: 0;
    min-height: 0;
    background-image: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    text-shadow: none;
    border-radius: 4px;
}}
.ai-toast-open:hover {{ background-color: {hover}; }}
.ai-toast .ai-toast-title {{ color: {text}; }}
.ai-toast .ai-toast-group,
.ai-toast .ai-toast-state {{
    font-size: {sz_sub}pt;
    font-weight: 600;
    color: {subtext};
}}
/* The same colours the glyph beside them already uses, from the
   .agent-status-glyph rules above: amber for ready, red for blocked,
   purple for background.
   Not the green -- that one is idle, a different thing entirely. */
.ai-toast-ready .ai-toast-state {{ color: #e0af68; }}
.ai-toast-blocked .ai-toast-state {{ color: #f7768e; }}
.ai-toast-background .ai-toast-state {{ color: #bb9af7; }}
.ai-toast .ai-toast-time {{
    font-size: {sz_sub}pt;
    color: {subtext};
}}
.ai-toast-close {{
    padding: 2px;
    min-width: 0;
    min-height: 0;
    color: {subtext};
}}
.ai-toast-close:hover {{ color: {text}; }}
/* Sits above the stack, so it reads as a control over them rather than
   as one more popup. Quiet until pointed at: it is never the thing the
   notification is for. */
.ai-toast-clear {{
    font-size: {sz_sub}pt;
    padding: 1px 8px;
    min-width: 0;
    min-height: 0;
    color: {subtext};
    background-color: {sidebar_bg};
    border: 1px solid {border};
    border-radius: 10px;
    box-shadow: 0 4px 14px rgba(0, 0, 0, 0.6);
}}
.ai-toast-clear:hover {{
    color: {text};
    background-color: {border};
}}
.ai-peek {{
    background-color: {sidebar_bg};
    padding: 2px 6px 2px 8px;
    min-height: 20px;
    border-radius: 4px;
    margin: 2px 4px;
}}
.ai-peek-top {{
    border: 1px solid {border};
}}
.ai-peek-bottom {{
    border: 1px solid {border};
}}
.ai-peek-arrow {{
    color: {subtext};
    font-size: {sz_sub}pt;
    margin-right: 2px;
}}
.ai-peek-slot {{
    margin-left: 2px;
    font-size: 11pt;
    font-weight: 800;
}}
.ai-peek-slot:hover {{ opacity: 0.85; }}
/* docked summary of every AI tab, at the foot of the sidebar */
.ai-statusbar {{
    border-top: 1px solid {border};
    padding: 3px 6px;
}}
.ai-statusbar-clock {{
    color: {subtext};
    font-size: {sz_sub}pt;
}}
.group-ai-summary {{
    margin-left: 4px;
    margin-right: 2px;
}}
.group-ai-summary .agent-status-glyph {{
    margin-left: 2px;
    font-size: 11pt;
    font-weight: 800;
}}
.group-ai-summary .agent-status {{
    margin-left: 2px;
}}
.adder {{ background-color: {adder_bg}; border-top: 1px solid {border};
         padding-top: 4px; }}
.adder button {{ padding: 4px 8px; font-size: {sz_btn}pt; color: {subtext}; }}
.adder button:hover {{ color: {strong}; background: {hover}; }}
.section {{ color: {subtext}; font-size: {sz_sub}pt; font-weight: 600;
           padding: 12px 8px 3px 8px; }}
.sidebar eventbox {{ background-color: transparent; }}
.note-tools {{ background-color: {sidebar_bg}; border-top: 1px solid {border};
              padding: 4px 6px; }}
.note-tools button {{ padding: 2px 8px; font-size: {sz_btn}pt; }}
.cmd-bar {{ background-color: {sidebar_bg}; border-top: 1px solid {border};
           padding: 4px 6px; }}
.cmd-bar button {{ padding: 2px 10px; font-size: {sz_btn}pt; }}
/* scrollers that let the two button bars shrink below their natural width */
.cmd-bar-scroll, .cmd-bar-scroll viewport,
.note-tools-scroll, .note-tools-scroll viewport {{
    background-color: {sidebar_bg}; }}
paned > separator {{
    min-width: 2px;
    padding: 0;
    margin: 0;
    background-image: none;
    background-color: transparent;
}}
scrollbar.term-scroll {{
    background-color: {bg};
    border-left: 1px solid {border};
}}
scrollbar.term-scroll trough {{ background-color: transparent; border: none; }}
scrollbar.term-scroll slider {{
    background-color: {slider_bg};
    border-radius: 7px;
    min-width: 9px;
    min-height: 40px;
    margin: 2px;
}}
scrollbar.term-scroll slider:hover {{ background-color: {slider_hover}; }}
scrollbar.term-scroll slider:active {{ background-color: {slider_active}; }}
.color-swatch,
.color-swatch:focus,
.color-swatch:focus:active {{
    background: transparent;
    border: none;
    border-radius: 50%;
    padding: 0;
    margin: 2px 4px;
    outline: none;
    outline-width: 0;
    box-shadow: none;
}}
.color-swatch:hover {{
    opacity: 0.8;
}}
.in-use-badge {{
    background-color: #ffffff;
    border: 1px solid #101016;
    border-radius: 50%;
    margin-top: -1px;
    margin-right: -1px;
}}
.swatch-check {{
    font-size: 10pt;
    font-weight: 900;
    color: #ffffff;
    text-shadow: 0px 1px 2px rgba(0, 0, 0, 0.7);
    margin: 0;
    padding: 0;
}}
.swatch-check.dark-text {{
    color: #111111;
    text-shadow: none;
}}
{grp_menu_css}
menuitem.grp-menu-item:hover {{ background-color: {selection}; color: {strong}; }}
.group-dot.grp-none {{ background-color: rgba(255, 255, 255, 0.12); border: 1px dashed rgba(255, 255, 255, 0.4); }}"#;

/// Classes only the Rust build has: the sidebar filter entry. It keeps
/// the theme's entry look, as Python's entries (find bar, dialogs) do.
const RS_CSS: &str = r#"
.sidebar entry.tab-filter {{ margin: 0 4px 2px 4px; }}
.sidebar row:selected .session-sub {{ color: alpha({strong}, 0.66); }}
.sidebar row .close {{ padding: 0; margin: 0; min-width: 18px; min-height: 18px; }}
vte-terminal {{ padding: 6px 8px; }}
scrollbar.term-scroll {{ border-left-color: transparent; }}
scrollbar.term-scroll slider {{ min-width: 5px; margin: 2px; border-radius: 4px; }}
dialog, dialog .dialog-action-area, dialog notebook > stack, dialog notebook > header {{ background-color: {sidebar_bg}; color: {text}; }}
dialog .dialog-action-area {{ padding: 4px 8px 8px 8px; }}
entry:focus {{ border-color: {accent}; box-shadow: inset 0 0 0 1px {accent}; }}
entry selection, textview text selection {{ background-color: {accent}; color: {bg}; }}
check:checked, radio:checked, check:checked:hover, radio:checked:hover {{ background-image: image({accent}); border-color: {accent}; color: {bg}; }}
.linked:not(.vertical) > entry:focus + button {{ border-left-color: {accent}; }}
button:focus {{ outline-color: {accent}; }}
button.suggested-action {{ background-image: none; background-color: {accent}; border-color: {accent}; color: {bg}; }}
"#;

/// Fill `{key}` from `vals` and turn `{{` / `}}` into braces.
fn fill_css(tpl: &str, vals: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(tpl.len() + 64 * 1024);
    let b = tpl.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if tpl[i..].starts_with("{{") {
            out.push('{');
            i += 2;
        } else if tpl[i..].starts_with("}}") {
            out.push('}');
            i += 2;
        } else if b[i] == b'{' {
            let end = tpl[i..].find('}').map(|e| i + e).unwrap_or(b.len() - 1);
            let key = &tpl[i + 1..end];
            match vals.iter().find(|(k, _)| *k == key) {
                Some((_, v)) => out.push_str(v),
                None => out.push_str(&tpl[i..=end]),
            }
            i = end + 1;
        } else {
            let ch = tpl[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

pub fn build_theme_css(theme_key: &str, ui_font_size: i32) -> String {
    let s = get_theme(theme_key);
    let light = s.is_light();
    let ui_sz = ui_font_size.clamp(6, 24);
    let sz_sub = (ui_sz - 2).max(6);
    let sz_btn = (ui_sz - 1).max(7);

    let mut bars = Vec::new();
    let mut hdrs = Vec::new();
    let mut dots = Vec::new();
    let mut menus = Vec::new();
    for (name, hx) in all_group_colors() {
        let (r, g, b) = parse_rgb_hex(hx);
        let lum = 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64;
        // light theme: a pale group colour turns darker, so its name reads
        // on white; a very pale one (white, light gray) darkens its bar too
        let dim = |v: u8| (v as f64 * 0.55) as u8;
        let darker = format!("#{:02x}{:02x}{:02x}", dim(r), dim(g), dim(b));
        let text_hx = if light {
            if lum > 110.0 { darker.clone() } else { hx.clone() }
        } else if lum < 130.0 {
            let lift = |v: u8| (v as f64 + (255.0 - v as f64) * 0.35).min(255.0) as u8;
            format!("#{:02x}{:02x}{:02x}", lift(r), lift(g), lift(b))
        } else {
            hx.clone()
        };
        let hx = &if light && lum > 200.0 { darker } else { hx.clone() };
        bars.push(format!(".group-bar.grp-{name} {{ background-color: {hx}; }}"));
        hdrs.push(format!(
            ".sidebar row.group-header.grp-{name} {{ background: rgba({r}, {g}, {b}, 0.08); }}\n\
             .sidebar row.group-header.grp-{name}:hover {{ background: rgba({r}, {g}, {b}, 0.15); }}\n\
             .sidebar row.group-header.grp-{name} .group-name,\n\
             .sidebar row.group-header.grp-{name} .group-chevron,\n\
             .sidebar row.group-header.grp-{name} .group-count {{ color: {text_hx}; }}"
        ));
        dots.push(format!(".group-dot.grp-{name} {{ background-color: {hx}; }}"));
        menus.push(format!(
            "menuitem.grp-menu-item.grp-{name} {{ background-color: rgba({r}, {g}, {b}, 0.08); color: {text_hx}; }}"
        ));
    }
    let (bars, hdrs, dots, menus) = (bars.join("\n"), hdrs.join("\n"), dots.join("\n"), menus.join("\n"));
    let (ui_s, sub_s, btn_s) = (ui_sz.to_string(), sz_sub.to_string(), sz_btn.to_string());
    let strong = if light { s.text } else { "#ffffff" };
    let vals: [(&str, &str); 20] = [
        ("accent", s.accent),
        ("adder_bg", s.adder_bg),
        ("bg", s.bg),
        ("border", s.border),
        ("hover", s.hover),
        ("selection", s.selection),
        ("sidebar_bg", s.sidebar_bg),
        ("slider_active", s.slider_active),
        ("slider_bg", s.slider_bg),
        ("slider_hover", s.slider_hover),
        ("subtext", s.subtext),
        ("text", s.text),
        ("strong", strong),
        ("ui_sz", &ui_s),
        ("sz_sub", &sub_s),
        ("sz_btn", &btn_s),
        ("grp_bar_css", &bars),
        ("grp_hdr_css", &hdrs),
        ("grp_dot_css", &dots),
        ("grp_menu_css", &menus),
    ];
    let tpl = if light {
        LIGHT_SWAPS.iter().fold(PY_CSS.to_string(), |t, (a, b)| t.replace(a, b))
    } else {
        PY_CSS.to_string()
    };
    let mut out = fill_css(&tpl, &vals);
    out.push_str(&fill_css(RS_CSS, &vals));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_css_fills_every_key_like_python() {
        let css = build_theme_css("tokyo-night", 10);
        assert!(!css.contains("{s"), "unfilled key");
        assert!(!css.contains("{{") && !css.contains("}}"));
        assert!(css.contains(".sidebar row label { font-size: 10pt; }"));
        assert!(css.contains(".session-sub { color: #7e7e8b; font-size: 8pt; }"));
        assert!(css.contains(".group-dot.grp-teal { background-color: #1abc9c; }"));
        assert!(css.contains("menuitem.grp-menu-item.grp-red"));
        assert!(css.contains("scrollbar.term-scroll slider"));
        // every brace opens and closes
        assert_eq!(css.matches('{').count(), css.matches('}').count());
        assert!(css.contains(".sidebar button:hover { color: #ffffff;"));
    }

    #[test]
    fn light_theme_turns_pale_colours_dark() {
        assert!(get_theme("light").is_light());
        assert!(SCHEMES.iter().filter(|s| s.key != "light").all(|s| !s.is_light()));
        let css = build_theme_css("light", 10);
        assert!(!css.contains("{s"), "unfilled key");
        assert_eq!(css.matches('{').count(), css.matches('}').count());
        // selected and pointed rows: the theme's dark text, not white
        assert!(css.contains("border-left-color: #0969da; color: #1f2328;"));
        assert!(css.contains(".sidebar button:hover { color: #1f2328;"));
        // the status colours: darker of the same hue
        assert!(css.contains(".ai-toast-ready .ai-toast-state { color: #9a6700; }"));
        assert!(css.contains(".ic-shell   { color: #1a7f37; }"));
        // a pale group: a darker name; the white group: a darker bar too
        assert!(css.contains(".group-bar.grp-white { background-color: #8c8c8c; }"));
        assert!(!css.contains(".group-bar.grp-white { background-color: #ffffff; }"));
        // the swatch check stays white on its colour
        assert!(css.contains(".swatch-check {\n    font-size: 10pt;\n    font-weight: 900;\n    color: #ffffff;"));
    }
}
