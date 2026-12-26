//! A chooser request outlives its method reply. Keep the public handle
//! stable while trying guest implementations and, if necessary, the host.
mod ask;
mod link;

use super::{DESKTOP, Peer, Result, TIMEOUT, fail_call};
use ask::Choice;
use dbus::{
    Message, MessageType, Path,
    arg::{PropMap, prop_cast},
    channel::Channel,
};
use link::{Link, Links};
use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

const ROOT: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";
const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const OPEN_URI: &str = "org.freedesktop.portal.OpenURI";
const IMPL: &str = "org.freedesktop.impl.portal.FileChooser";

fn log(reason: impl std::fmt::Display) {
    eprintln!("nk portal bridge: {reason}");
    let state = env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")));
    if let Some(dir) = state.map(|p| p.join("nook"))
        && fs::create_dir_all(&dir).is_ok()
        && let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("portals.log"))
    {
        let _ = writeln!(file, "{reason}");
    }
}

fn response(code: u32) -> Result<Message> {
    Ok(Message::new_signal(ROOT, REQUEST, "Response")?.append2(code, PropMap::new()))
}

struct Pending {
    sender: String,
    // xdg-open leaves the bus as soon as it has the request handle.
    outlives_sender: bool,
    result: Receiver<Message>,
    // Dropping the sender closes the active picker, including on peer exit.
    _cancel: mpsc::Sender<()>,
}

pub(super) struct Chooser {
    files: bool,
    links: Option<Links>,
    active: HashMap<String, Pending>,
}

impl Chooser {
    /// None if the host handles both files and links.
    pub fn from_env() -> Option<Self> {
        let files = env::var_os("NOOK_GUEST_CHOOSER").is_some();
        let links = Links::from_env();
        (files || links.is_some()).then(|| Self {
            files,
            links,
            active: HashMap::new(),
        })
    }

    pub fn disconnect(&mut self, sender: &str) {
        self.active
            .retain(|_, req| req.outlives_sender || req.sender != sender);
    }

    pub fn poll(&mut self, local: &Channel) {
        self.active.retain(|_, req| {
            match req.result.try_recv() {
                Ok(response) => {
                    let _ = local.send(response);
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => log("chooser worker stopped"),
            }
            false
        });
    }

    pub fn handle(
        &mut self,
        local: &Channel,
        call: &Message,
        sender: &str,
        host: &str,
    ) -> Result<bool> {
        if call.interface().as_deref() == Some(REQUEST)
            && call.member().as_deref() == Some("Close")
            && let Some(path) = call.path()
            && let Some(req) = self.active.get(&*path)
        {
            if req.sender != sender {
                fail_call(local, call, "request belongs to another peer")?;
            } else {
                self.active.remove(&*path);
                if !call.get_no_reply() {
                    local
                        .send(call.method_return())
                        .map_err(|_| "session bus disconnected")?;
                }
            }
            return Ok(true);
        }
        if call.path().as_deref() != Some(ROOT) {
            return Ok(false);
        }
        let result = match (call.interface().as_deref(), call.member().as_deref()) {
            (Some(FILE_CHOOSER), Some("OpenFile" | "SaveFile" | "SaveFiles")) if self.files => {
                self.start(local, call, sender, host, None)
            }
            (Some(OPEN_URI), Some("OpenURI")) => {
                let (Some(links), Ok((_, uri, options))) =
                    (&mut self.links, call.read3::<String, String, PropMap>())
                else {
                    return Ok(false);
                };
                let token = prop_cast::<String>(&options, "activation_token").cloned();
                let Some(link) = links.link(uri, token) else {
                    return Ok(false);
                };
                self.start(local, call, sender, host, Some(link))
            }
            (Some(OPEN_URI), Some("SchemeSupported")) if !call.get_no_reply() => {
                let (Some(links), Ok(scheme)) = (&self.links, call.read1::<String>()) else {
                    return Ok(false);
                };
                let Some(link) = links.scheme(&scheme) else {
                    return Ok(false);
                };
                self.scheme_supported(call, sender, host, link)
            }
            _ => return Ok(false),
        };
        if let Err(error) = result {
            fail_call(local, call, &error.to_string())?;
        }
        Ok(true)
    }

    // A lookup starts a process, so it must not hold up the bridge.
    fn scheme_supported(
        &mut self,
        call: &Message,
        sender: &str,
        host: &str,
        link: Link,
    ) -> Result<()> {
        let serial = call.get_serial().ok_or("missing serial")?;
        let reply = call.method_return();
        let failure = call.error(
            &"org.freedesktop.DBus.Error.Failed".into(),
            c"Host portal call failed",
        );
        // Not an object path, so no Close can name it.
        let key = format!("{sender} {serial}");
        self.spawn(key, call, sender, host, false, move |request| {
            Some(match request.scheme_supported(&link) {
                Ok(supported) => reply.append1(supported),
                Err(error) => {
                    log(error);
                    failure
                }
            })
        })
    }

    fn spawn(
        &mut self,
        key: String,
        call: &Message,
        sender: &str,
        host: &str,
        outlives_sender: bool,
        work: impl FnOnce(Request) -> Option<Message> + Send + 'static,
    ) -> Result<()> {
        let (tx, result) = mpsc::channel();
        let (cancel, closed) = mpsc::channel();
        let request = Request {
            call: call.duplicate()?,
            closed,
            host: host.into(),
        };
        thread::Builder::new().spawn(move || {
            if let Some(message) = work(request) {
                let _ = tx.send(message);
            }
        })?;
        self.active.insert(
            key,
            Pending {
                sender: sender.into(),
                outlives_sender,
                result,
                _cancel: cancel,
            },
        );
        Ok(())
    }

    fn start(
        &mut self,
        local: &Channel,
        call: &Message,
        sender: &str,
        host: &str,
        link: Option<Link>,
    ) -> Result<()> {
        let (_, _, options) = call.read3::<String, String, PropMap>()?;
        let default = format!("nook_{}", call.get_serial().ok_or("missing serial")?);
        let token = prop_cast::<String>(&options, "handle_token").unwrap_or(&default);
        if token.is_empty() || token.contains('/') {
            return Err("invalid handle token".into());
        }
        let peer = sender.trim_start_matches(':').replace('.', "_");
        let path = Path::new(format!("{ROOT}/request/{peer}/{token}"))?;
        if self.active.contains_key(&*path) {
            return Err("handle already in use".into());
        }
        let mut response = Message::new_signal(path.to_string(), REQUEST, "Response")?;
        response.set_destination(Some(sender.into()));
        let handle = path.clone();
        let outlives_sender = link.is_some();
        self.spawn(
            path.to_string(),
            call,
            sender,
            host,
            outlives_sender,
            move |request| {
                let result = match &link {
                    Some(link) => request.open_link(link),
                    None => request.pick_files(&handle),
                };
                match result {
                    Ok(reply) => response.append_items(&reply?.get_items()),
                    Err(error) => {
                        log(error);
                        response = response.append2(2u32, PropMap::new());
                    }
                }
                Some(response)
            },
        )?;
        local
            .send(call.method_return().append1(path))
            .map_err(|_| "session bus disconnected")?;
        Ok(())
    }
}

struct Request {
    call: Message,
    closed: Receiver<()>,
    host: String,
}

impl Request {
    fn cancelled(&self) -> bool {
        !matches!(self.closed.try_recv(), Err(TryRecvError::Empty))
    }

    fn pick_files(&self, path: &Path) -> Result<Option<Message>> {
        match self.ask() {
            Ok(Choice::Guest) => {}
            Ok(Choice::Host) => return self.host(),
            Ok(Choice::Cancel) => return Ok(Some(response(1)?)),
            Err(error) => {
                log(format!(
                    "could not ask where to pick files: {error}, trying host"
                ));
                return self.host();
            }
        }
        for backend in super::backends::candidates() {
            if self.cancelled() {
                return Ok(None);
            }
            match self.guest(&backend, path) {
                Ok(reply) => return Ok(reply),
                Err(error) => log(format!("{backend}: {error}")),
            }
        }
        if self.cancelled() {
            return Ok(None);
        }
        log("no available guest file chooser, trying host");
        self.host()
    }

    fn guest(&self, backend: &str, path: &Path) -> Result<Option<Message>> {
        let bus = Channel::get_private(dbus::channel::BusType::Session)?;
        let (parent, title, mut options) = self.call.read3::<String, String, PropMap>()?;
        options.remove("handle_token");
        let call = Message::new_method_call(backend, ROOT, IMPL, self.call.member().unwrap())?
            .append3(path.clone(), "", parent)
            .append2(title, options);
        let serial = bus.send(call).map_err(|_| "guest bus disconnected")?;
        loop {
            if self.cancelled() {
                close(&bus, backend, path, "org.freedesktop.impl.portal.Request")?;
                return Ok(None);
            }
            bus.read_write(Some(Duration::from_millis(50)))
                .map_err(|_| "guest bus disconnected")?;
            while let Some(mut reply) = bus.pop_message() {
                if reply.get_reply_serial() == Some(serial) {
                    reply.as_result()?;
                    let (code, _) = reply.read2::<u32, PropMap>()?;
                    if code > 1 {
                        return Err("guest chooser failed".into());
                    }
                    return Ok(Some(reply));
                }
            }
        }
    }

    fn host_call(&self) -> Result<Message> {
        let mut call = Message::new_method_call(
            DESKTOP,
            ROOT,
            self.call
                .interface()
                .ok_or("portal call has no interface")?,
            self.call.member().ok_or("portal call has no member")?,
        )?;
        call.append_items(&self.call.get_items());
        Ok(call)
    }

    fn host(&self) -> Result<Option<Message>> {
        // Use the same filtered, Flatpak-identified connection as other
        // portal calls. Only the host frontend can grant document access.
        let peer = Peer::connect(&self.host)?;
        super::bus_call(
            &peer.upstream,
            "AddMatch",
            &[format!("type='signal',sender='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{DESKTOP}'").into()],
        )?;
        if self.cancelled() {
            return Ok(None);
        }
        let serial = peer
            .upstream
            .send(self.host_call()?)
            .map_err(|_| "host bus disconnected")?;
        let mut handle = None;
        let mut early = HashMap::new();
        loop {
            if self.cancelled() {
                if let Some(path) = handle {
                    close(&peer.upstream, DESKTOP, &path, REQUEST)?;
                }
                return Ok(None);
            }
            peer.upstream
                .read_write(Some(Duration::from_millis(50)))
                .map_err(|_| "host bus disconnected")?;
            while let Some(mut msg) = peer.upstream.pop_message() {
                if msg.get_reply_serial() == Some(serial) {
                    msg.as_result()?;
                    let path = msg.read1::<Path<'static>>()?;
                    if let Some(response) = early.remove(&path) {
                        return Ok(Some(response));
                    }
                    handle = Some(path);
                } else if msg.sender().as_deref() == Some("org.freedesktop.DBus")
                    && msg.member().as_deref() == Some("NameOwnerChanged")
                {
                    let (name, old, _) = msg.read3::<String, String, String>()?;
                    if name == DESKTOP && !old.is_empty() {
                        return Err("host portal exited during the request".into());
                    }
                } else if msg.msg_type() == MessageType::Signal
                    && msg.interface().as_deref() == Some(REQUEST)
                    && msg.member().as_deref() == Some("Response")
                    && let Some(path) = msg.path().map(|p| p.into_static())
                {
                    if handle.as_ref() == Some(&path) {
                        return Ok(Some(msg));
                    }
                    if handle.is_none() {
                        early.insert(path, msg);
                    }
                }
            }
        }
    }
}

fn close(bus: &Channel, name: &str, path: &Path, interface: &str) -> Result<()> {
    let mut call = Message::new_method_call(name, path.clone(), interface, "Close")?;
    call.set_no_reply(true);
    let _ = bus.send(call);
    bus.flush();
    Ok(())
}
