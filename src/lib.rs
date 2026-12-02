//! IntelliJ LSP for OpenIDEA.
//!
//! The plugin itself is small on purpose. It carries the `ij-lsp` proxy for both
//! platforms, writes the right one onto the machine the project lives on, and
//! then hands everything else to that native program: downloading
//! `intellij-server`, writing the language definitions under
//! `~/.openidea/config/languages/`, starting one shared TCP server and serving a
//! control plane the IDE can ask for status and settings.
//!
//! Why that split: the host's file API cannot set an executable bit, its process
//! handles die with the call that started them, and a single write is capped at
//! 16 MiB — while the server archive alone is 390 MiB. A native program has none
//! of those limits, and it behaves the same whether the project is local or
//! remote.

use openidea_plugin::views::{View, Views, ViewEvent, Viewport};
use openidea_plugin::{Error, Invocation, NotificationLevel, Plugin, StatusItem, register_plugin};

/// Public so the manifest test can check the command list against `plugin.toml`.
/// Nothing outside the plugin calls it at run time.
pub mod commands;
mod control;
mod install;
mod panel;
mod paths;
mod progress;
mod run;
/// Public so the manifest test can keep `settings.schema.json` in step with the
/// keys the code reads. Nothing outside the plugin uses it at run time.
pub mod settings;

use crate::paths::Paths;

pub struct IjLsp {
    paths: Option<Paths>,
}

impl Default for IjLsp {
    fn default() -> Self {
        Self { paths: None }
    }
}

impl Plugin for IjLsp {
    fn activate(&mut self, _ctx: &openidea_plugin::Context) -> Result<(), Error> {
        let Ok(paths) = Paths::discover() else {
            // Failing activation would make the IDE disable the plugin, and the
            // commands that explain what went wrong would go with it.
            return Ok(());
        };
        // Nothing here may touch the control plane. `activate` runs from
        // `Host::startup_finished`, inside the openidea-server's own
        // `Runtime::block_on` on the main thread, and every `host::fetch` becomes
        // `net_runtime().block_on(..)` underneath — a runtime started from
        // within a runtime. tokio turns that into a panic, and the panic takes
        // the whole server down: no projects open, nothing on screen saying why.
        //
        // So the plane is started lazily, by the first command or by
        // `ij-lsp.status`, where the call is not on that thread. All that is
        // left here reads files, which is safe anywhere.
        let binary = host_has_binary(&paths);
        let tooltip = if binary {
            format!("{}, 控制面 {}", paths.app_abs, control::published_url(&paths))
        } else {
            format!("{}, 还没部署中转程序（运行「配置并启用」）", paths.app_abs)
        };
        openidea_plugin::host::set_status_item(
            "ij-lsp",
            &StatusItem {
                text: "IntelliJ LSP".to_owned(),
                tooltip: Some(tooltip),
                command: Some("ij-lsp.status".to_owned()),
            },
        );
        self.paths = Some(paths);
        Ok(())
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation<'_>, _arg: Option<&str>) -> Result<Option<String>, Error> {
        let paths = match &self.paths {
            Some(paths) => paths,
            None => {
                self.paths = Some(Paths::discover()?);
                self.paths.as_ref().expect("just set")
            }
        };
        match commands::run(id, paths, ctx) {
            Ok(value) => Ok(value),
            Err(error) => {
                // A returned error is easy to miss: the IDE may only put it in a
                // log nobody is looking at, and the click looks like it did nothing.
                // Say it in a notification as well, then still report the failure.
                openidea_plugin::host::notify(
                    NotificationLevel::Error,
                    "IntelliJ LSP",
                    &format!("{id} 失败：{error}"),
                );
                Err(error)
            }
        }
    }
}

fn host_has_binary(paths: &Paths) -> bool {
    openidea_plugin::host::fs::stat(&paths.binary()).map(|stat| stat.size > 0).unwrap_or(false)
}

impl IjLsp {
    fn paths(&mut self) -> Result<&Paths, Error> {
        if self.paths.is_none() {
            self.paths = Some(Paths::discover()?);
        }
        Ok(self.paths.as_ref().expect("just set"))
    }
}

impl Views for IjLsp {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, _ctx: &Invocation<'_>) -> Result<View, Error> {
        Ok(panel::render())
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation<'_>) -> Result<(), Error> {
        let ViewEvent::Message(text) = event else {
            // The page has no tree, form or table: a click anywhere in it arrives
            // as a message. Anything else is the IDE telling us it was closed.
            return Ok(());
        };
        let paths = self.paths()?.clone();
        panel::handle(&paths, &text, ctx)
    }
}

register_plugin!(IjLsp, views);
