//! The chooser process owns one window. The bridge owns session state.
use super::{Request, Result};
use dbus::arg::{PropMap, prop_cast};
use std::{
    env,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

#[derive(Default)]
pub(super) struct Focus {
    host: AtomicBool,
}

pub(super) enum Choice {
    Guest,
    Host,
    Cancel,
}

impl Request {
    pub(super) fn ask(&self) -> Result<Choice> {
        let Some(program) = env::var_os("NOOK_ASK_CHOOSER") else {
            return Ok(Choice::Guest);
        };
        let (_, _, options) = self.call.read3::<String, String, PropMap>()?;
        let operation = match self.call.member().as_deref() {
            Some("SaveFiles") => "save-files",
            Some("SaveFile") => "save",
            _ if prop_cast::<bool>(&options, "directory") == Some(&true) => "directory",
            _ if prop_cast::<bool>(&options, "multiple") == Some(&true) => "files",
            _ => "open",
        };
        let initial = if self.focus.host.load(Ordering::Relaxed) {
            "host"
        } else {
            "guest"
        };
        let mut dialog = Command::new(program)
            .arg(env::var("NOOK_SANDBOX")?)
            .args([operation, initial])
            .stdout(Stdio::piped())
            .spawn()?;
        while dialog.try_wait()?.is_none() {
            if self.cancelled() {
                let _ = dialog.kill();
                dialog.wait()?;
                return Ok(Choice::Cancel);
            }
            thread::sleep(Duration::from_millis(25));
        }
        let output = dialog.wait_with_output()?;
        if !output.status.success() {
            return Err(format!("chooser exited with {}", output.status).into());
        }
        let host = match output.stdout.as_slice() {
            b"host\n" => true,
            b"guest\n" => false,
            b"cancel\n" => return Ok(Choice::Cancel),
            _ => return Err("invalid chooser response".into()),
        };
        self.focus.host.store(host, Ordering::Relaxed);
        Ok(if host { Choice::Host } else { Choice::Guest })
    }
}
