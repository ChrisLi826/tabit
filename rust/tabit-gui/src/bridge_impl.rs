//! `TabitBridge` implementation dispatching requests safely onto the GTK
//! main thread via zero-RWX `tabit_vte::events::idle_add` + `sync_channel(1)`.

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::time::Duration;
use tabit_core::config::{config_dir, load_settings};
use tabit_server::TabitBridge;
use tabit_vte::events::idle_add;
use tabit_vte::gtk::render_svg_to_png;

pub enum GuiCommand {
    Snapshot,
    Screen {
        id: String,
        color: bool,
        back: usize,
        cols: Option<u16>,
        rows: Option<u16>,
    },
    Act {
        id: String,
        op: String,
        body: Value,
    },
    Manage {
        op: String,
        target: Option<String>,
        body: Value,
    },
    TabOps {
        op: String,
        target: Option<String>,
        body: Value,
    },
    Admin {
        op: String,
        body: Value,
    },
}

pub type DispatchFn = Box<dyn Fn(GuiCommand) -> Result<(u16, Value), String> + Send + Sync>;

pub struct GtkTabitBridge {
    pub share: PathBuf,
    pub assets: PathBuf,
    pub uploads: PathBuf,
    pub config: PathBuf,
    pub planner_md: PathBuf,
    pub planner_json: PathBuf,
    dispatch: DispatchFn,
}

impl GtkTabitBridge {
    pub fn new(share: PathBuf, assets: PathBuf, config: PathBuf, dispatch: DispatchFn) -> Self {
        let uploads = share.join("uploads");
        let planner_md = share.join("planner.md");
        let planner_json = share.join("planner.json");
        Self {
            share,
            assets,
            uploads,
            config,
            planner_md,
            planner_json,
            dispatch,
        }
    }

    pub fn dispatch_on_idle<F, R>(f: F) -> Result<R, String>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let (tx, rx) = sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let c_flag = Arc::clone(&cancelled);
        idle_add(move || {
            if c_flag.load(Ordering::Acquire) {
                return;
            }
            let _ = tx.send(f());
        });
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(v) => Ok(v),
            Err(_) => {
                cancelled.store(true, Ordering::Release);
                Err("tabit busy".to_string())
            }
        }
    }

    fn call(&self, cmd: GuiCommand) -> (u16, Value) {
        match (self.dispatch)(cmd) {
            Ok(res) => res,
            Err(msg) => (503, json!({ "error": msg })),
        }
    }
}

impl TabitBridge for GtkTabitBridge {
    fn snapshot(&self) -> Result<Value, (u16, Value)> {
        match (self.dispatch)(GuiCommand::Snapshot) {
            Ok((200, v)) => Ok(v),
            Ok((c, v)) => Err((c, v)),
            Err(msg) => Err((503, json!({ "error": msg }))),
        }
    }

    fn tab_screen(
        &self,
        id: &str,
        color: bool,
        back: usize,
        cols: Option<u16>,
        rows: Option<u16>,
    ) -> (u16, Value) {
        self.call(GuiCommand::Screen {
            id: id.to_string(),
            color,
            back,
            cols,
            rows,
        })
    }

    fn tab_act(&self, id: &str, op: &str, body: &Value) -> (u16, Value) {
        self.call(GuiCommand::Act {
            id: id.to_string(),
            op: op.to_string(),
            body: body.clone(),
        })
    }

    fn tab_manage(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
        self.call(GuiCommand::Manage {
            op: op.to_string(),
            target: target.map(str::to_string),
            body: body.clone(),
        })
    }

    fn admin(&self, op: &str, body: &Value) -> (u16, Value) {
        self.call(GuiCommand::Admin {
            op: op.to_string(),
            body: body.clone(),
        })
    }

    fn new_options(&self) -> Value {
        json!({
            "serial": crate::session::detect_serial_ports(),
            "connect": crate::session::has_ssh_tool(),
            "connect_envs": crate::session::ssh_tool_envs(),
        })
    }

    fn tab_ops(&self, op: &str, target: Option<&str>, body: &Value) -> (u16, Value) {
        self.call(GuiCommand::TabOps {
            op: op.to_string(),
            target: target.map(str::to_string),
            body: body.clone(),
        })
    }

    fn send_enabled(&self) -> bool {
        let s = load_settings(&config_dir().join("settings.json"));
        s.get("remote_send").and_then(|v| v.as_bool()).unwrap_or(false)
    }

    fn files_enabled(&self) -> bool {
        let s = load_settings(&config_dir().join("settings.json"));
        s.get("remote_files").and_then(|v| v.as_bool()).unwrap_or(false)
    }

    fn share_dir(&self) -> PathBuf {
        self.share.clone()
    }

    fn asset_dir(&self) -> PathBuf {
        self.assets.clone()
    }

    fn upload_dir(&self) -> PathBuf {
        self.uploads.clone()
    }

    fn config_dir(&self) -> PathBuf {
        self.config.clone()
    }

    fn planner_file(&self) -> PathBuf {
        self.planner_md.clone()
    }

    fn planner_conf(&self) -> PathBuf {
        self.planner_json.clone()
    }

    fn render_svg_png(&self, svg_bytes: &[u8], size: i32) -> Option<Vec<u8>> {
        render_svg_to_png(svg_bytes, size)
    }
}
