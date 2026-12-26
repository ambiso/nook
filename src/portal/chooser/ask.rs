//! The chooser process owns one window. The bridge owns session state.
use super::{Request, Result};
use dbus::arg::{PropMap, prop_cast};
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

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
        let multiple = prop_cast::<bool>(&options, "multiple") == Some(&true);
        let operation = match self.call.member().as_deref() {
            Some("SaveFiles") => "save-files",
            Some("SaveFile") => "save",
            _ if prop_cast::<bool>(&options, "directory") == Some(&true) => {
                if multiple {
                    "directories"
                } else {
                    "directory"
                }
            }
            _ if multiple => "files",
            _ => "open",
        };
        // The guest runtime directory survives a bridge restart, but is
        // private to one instance and disappears with its user session.
        let marker = PathBuf::from(env::var("XDG_RUNTIME_DIR")?).join("nook-chooser-host");
        let initial = if marker.is_file() { "host" } else { "guest" };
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
        let update = if host {
            fs::File::create_new(marker).map(drop)
        } else {
            fs::remove_file(marker)
        };
        if let Err(error) = update
            && !matches!(
                (host, error.kind()),
                (true, std::io::ErrorKind::AlreadyExists) | (false, std::io::ErrorKind::NotFound)
            )
        {
            super::log(format!("could not remember file chooser focus: {error}"));
        }
        Ok(if host { Choice::Host } else { Choice::Guest })
    }
}
