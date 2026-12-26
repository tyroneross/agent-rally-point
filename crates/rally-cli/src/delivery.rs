// SPDX-FileCopyrightText: 2025-2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0
//! One enrolled pair, two independent room logs. The SSH client exchanges only
//! addressed handoffs and their receipts. Snapshot files are replaceable views,
//! never the source of truth for an acknowledged or attempted terminal write.
use super::*;
use delivery_local::with_room;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

type Outcome<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct Config {
    local: String,
    remote: String,
    peer_root: Option<PathBuf>,
    peer: Option<String>,
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Endpoint {
    session: String,
    binding: String,
}
#[derive(Serialize, Deserialize, Clone)]
struct Request {
    id: String,
    sender: String,
    origin: Endpoint,
    target: String,
    receiver: Endpoint,
    subject: String,
    summary: Option<String>,
    scope: Vec<String>,
}
#[derive(Serialize, Deserialize)]
struct Ack {
    request: String,
    digest: String,
    imported: String,
    reply: String,
    receiver: String,
}
#[derive(Serialize, Deserialize)]
struct Packet {
    version: u8,
    from: String,
    to: String,
    root: PathBuf,
    destination: PathBuf,
    endpoints: BTreeMap<String, Endpoint>,
    requests: Vec<Request>,
    receipts: Vec<Ack>,
}
struct Pair {
    dir: PathBuf,
    root: PathBuf,
    cfg: Config,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn load<T: serde::de::DeserializeOwned>(src: impl Read) -> Outcome<T> {
    let mut buf = Vec::new();
    src.take(LIMIT + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > LIMIT {
        return Err("delivery packet too large".into());
    }
    Ok(serde_json::from_slice(&buf)?)
}
fn save(path: &Path, value: &impl Serialize) -> Outcome<()> {
    let body = serde_json::to_vec(value)?;
    if body.len() as u64 > LIMIT {
        return Err("delivery packet too large".into());
    }
    if fs::read(path).ok().as_deref() == Some(&body) {
        return Ok(());
    }
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options.open(&tmp)?;
    f.write_all(&body)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}
impl Pair {
    fn open() -> Outcome<Self> {
        let root = repo_root()?.canonicalize()?;
        let dir = PathBuf::from(env::var_os("HOME").ok_or("no home")?)
            .join(".config/rally-delivery")
            .join(digest(root.as_os_str().as_encoded_bytes()));
        let config = dir.join("config.json");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            for p in [&dir, &config] {
                let m = p.symlink_metadata()?;
                if m.is_symlink() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0
                {
                    return Err("insecure delivery configuration".into());
                }
            }
        }
        let cfg: Config = load(fs::File::open(config)?)?;
        Ok(Self { dir, root, cfg })
    }
    fn accepts(&self, p: &Packet) -> bool {
        p.version == 1
            && !self.cfg.remote.is_empty()
            && p.from == self.cfg.remote
            && p.to == self.cfg.local
            && p.destination == self.root
            && Some(&p.root) == self.cfg.peer_root.as_ref()
    }
    fn incoming(&self) -> Outcome<Packet> {
        let p = load(fs::File::open(self.dir.join("remote.json"))?)?;
        if !self.accepts(&p) {
            return Err("wrong delivery peer or room".into());
        }
        Ok(p)
    }
    fn receive(&self, p: Packet) -> Outcome<()> {
        if !self.accepts(&p) {
            return Err("wrong delivery peer or room".into());
        }
        save(&self.dir.join("remote.json"), &p)
    }
    fn offer(&self) -> Outcome<Packet> {
        let p: Packet = load(fs::File::open(self.dir.join("offer.json"))?)?;
        if p.from != self.cfg.local
            || p.to != self.cfg.remote
            || p.root != self.root
            || Some(&p.destination) != self.cfg.peer_root.as_ref()
        {
            return Err("stale delivery pairing".into());
        }
        Ok(p)
    }
}
pub(super) fn enabled() -> bool {
    Pair::open().is_ok()
}

// At creation, bind the target to a previously advertised exact pane. If
// offline, retain that binding. A new session with the same name cannot inherit it.
pub(super) fn route(sender: &str, target: &str) -> Option<String> {
    let pair = Pair::open().ok()?;
    let ours = pair.offer().ok()?;
    let theirs = pair.incoming().ok()?;
    if ours.endpoints.contains_key(target)
        || theirs.endpoints.contains_key(sender)
        || current_protocol_session(Some(sender)).from_session_id()
            != managed_protocol_session_id(&ours.endpoints.get(sender)?.session, sender)
    {
        return None;
    }
    let receiver = theirs.endpoints.get(target)?;
    // Persist both session generations in the durable request. Reading an
    // authenticated receipt must still work if either endpoint has exited.
    serde_json::to_string(&(
        pin(&pair.cfg.remote, &theirs.root, receiver),
        ours.endpoints.get(sender)?,
        receiver,
    ))
    .ok()
}
fn pin(machine: &str, root: &Path, receiver: &Endpoint) -> String {
    digest(&serde_json::to_vec(&(machine, root, receiver)).expect("registered UTF-8 path"))
}
pub(super) fn valid_id(s: &str) -> bool {
    s.starts_with("fact_")
        && s.len() <= 96
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
fn request(f: &Fact, p: &Packet, peer: &Packet) -> Option<Request> {
    let sender = f.tool.as_ref()?;
    let target = f.target.as_ref()?;
    let route = f
        .evidence
        .iter()
        .find_map(|e| e.strip_prefix("delivery:peer="))?;
    let (key, origin, receiver): (String, Endpoint, Endpoint) = serde_json::from_str(route).ok()?;
    if f.kind != FactKind::Handoff
        || f.ref_id.is_some()
        || key != pin(&peer.from, &peer.root, &receiver)
        || p.endpoints.contains_key(target)
        || peer.endpoints.contains_key(sender)
        || f.from_session_id.as_deref()
            != Some(&managed_protocol_session_id(&origin.session, sender))
    {
        return None;
    }
    Some(Request {
        id: f.event_id.clone(),
        sender: sender.clone(),
        origin,
        target: target.clone(),
        receiver,
        subject: f.subject.clone(),
        summary: f.summary.clone(),
        scope: f.scope.clone(),
    })
}

fn record_ack(room: &RoomStore, r: &Request, ack: &Ack) -> Result<()> {
    let lease = managed_protocol_session_id(&r.receiver.session, &r.target);
    if ack.receiver != lease
        || !valid_id(&ack.imported)
        || !valid_id(&ack.reply)
        || ack.request != r.id
        || ack.digest != digest(&serde_json::to_vec(r).expect("request"))
    {
        return Ok(());
    }
    let binding = resolve_referenced_handoff_binding(
        room,
        &r.target,
        &lease,
        &r.id,
        Some(&r.sender),
        None,
        Some("acked"),
    )?;
    let mut evidence = binding.markers;
    evidence.extend([
        format!("protocol:idempotency_key=peer-{}", ack.reply),
        format!("delivery:ack={}", ack.reply),
        format!("delivery:import={}", ack.imported),
    ]);
    let fact = Fact {
        schema: FACT_SCHEMA.into(),
        event_id: new_id("fact"),
        thread_id: binding.correlation_id,
        kind: FactKind::Handoff,
        tool: Some(r.target.clone()),
        target: Some(r.sender.clone()),
        from_session_id: Some(lease),
        subject: "Received".into(),
        ref_id: Some(r.id.clone()),
        created_at: now_string(),
        evidence,
        ..Default::default()
    };
    room.append_fact_verified(&fact)?.into_fact_reporting();
    Ok(())
}

fn import(room: &RoomStore, r: &Request, live: bool) -> Result<Option<Fact>> {
    let tag = format!("delivery:source={}", r.id);
    let hash = format!(
        "delivery:digest={}",
        digest(&serde_json::to_vec(r).expect("request"))
    );
    let existing = room
        .facts_of_kinds(&["handoff".into()])?
        .into_iter()
        .find(|f| f.evidence.contains(&tag));
    if let Some(f) = existing {
        if !f.evidence.contains(&hash) {
            return Err(RallyError::Usage("changed peer handoff".into()));
        }
        return Ok(Some(f));
    }
    if !live {
        return Ok(None);
    }
    let fact = Fact {
        schema: FACT_SCHEMA.into(),
        event_id: new_id("fact"),
        thread_id: new_id("room"),
        kind: FactKind::Handoff,
        tool: Some(r.sender.clone()),
        target: Some(r.target.clone()),
        from_session_id: Some(managed_protocol_session_id(&r.origin.session, &r.sender)),
        subject: r.subject.clone(),
        summary: r.summary.clone(),
        scope: r.scope.clone(),
        created_at: now_string(),
        evidence: vec![tag, hash],
        ..Default::default()
    };
    Ok(Some(room.append_fact_verified(&fact)?.fact))
}

fn sync_room(pair: &Pair, floor: i64, sessions: &[(i64, ManagedSession)]) -> Outcome<()> {
    let endpoints = sessions
        .iter()
        .filter_map(|(_, s)| {
            Some((
                s.tool.clone(),
                Endpoint {
                    binding: retry_binding(s)?,
                    session: s.session_id.clone(),
                },
            ))
        })
        .collect();
    let mut packet = Packet {
        version: 1,
        from: pair.cfg.local.clone(),
        to: pair.cfg.remote.clone(),
        root: pair.root.clone(),
        destination: pair.cfg.peer_root.clone().ok_or("missing peer root")?,
        endpoints,
        requests: vec![],
        receipts: vec![],
    };
    if packet.endpoints.is_empty()
        && pair
            .offer()
            .is_ok_and(|p| p.endpoints.is_empty() && p.receipts.is_empty() && p.requests.is_empty())
        && pair
            .incoming()
            .is_ok_and(|p| p.requests.is_empty() && p.receipts.is_empty())
    {
        return Ok(());
    }
    if let Ok(peer) = pair.incoming() {
        let mut pending = vec![];
        with_room(|room| {
            let mut open = room.snapshot()?.open_handoffs;
            open.sort_by_key(|f| f.seq);
            for f in open.iter().filter(|f| f.seq > floor) {
                let Some(r) = request(f, &packet, &peer) else {
                    continue;
                };
                if prior_receiver_ack(&room.reply_facts(&r.id)?, &r.id, &r.target).is_some() {
                    continue;
                }
                if let Some(ack) = peer.receipts.iter().find(|a| a.request == r.id)
                    && let Err(err) = record_ack(room, &r, ack)
                {
                    eprintln!("receipt {}: {err}", r.id)
                }
                packet.requests.push(r);
            }
            let mut busy = BTreeSet::new();
            for r in &peer.requests {
                if !valid_id(&r.id)
                    || packet.endpoints.contains_key(&r.sender)
                    || rally_protocol::ledger::validate_agent_id(&r.sender).is_err()
                    || matches!(r.sender.as_str(), SYSTEM_TOOL | INJECT_SENDER_UNIDENTIFIED)
                {
                    continue;
                }
                let live = packet.endpoints.get(&r.target) == Some(&r.receiver)
                    && peer.endpoints.get(&r.sender) == Some(&r.origin);
                let local = match import(room, r, live) {
                    Ok(Some(local)) => local,
                    Ok(None) => continue,
                    Err(err) => {
                        eprintln!("import {}: {err}", r.id);
                        continue;
                    }
                };
                let replies = room.reply_facts(&local.event_id)?;
                if let Some(a) = prior_receiver_ack(&replies, &local.event_id, &r.target) {
                    let lease = managed_protocol_session_id(&r.receiver.session, &r.target);
                    if let Some(reply) = replies.iter().find(|f| {
                        f.event_id == a["event_id"] && f.from_session_id.as_ref() == Some(&lease)
                    }) {
                        packet.receipts.push(Ack {
                            request: r.id.clone(),
                            digest: digest(&serde_json::to_vec(r).expect("request")),
                            imported: local.event_id,
                            reply: reply.event_id.clone(),
                            receiver: lease,
                        });
                    }
                } else if live
                    && !replies
                        .iter()
                        .any(|f| f.kind == FactKind::Wake && f.status.as_deref() == Some("failed"))
                    && busy.insert(r.target.clone())
                    && !replies.iter().any(|f| f.kind == FactKind::Wake)
                {
                    pending.push((r, local.event_id));
                }
            }
            Ok(())
        })?;
        save(&pair.dir.join("offer.json"), &packet)?;
        for (r, id) in pending {
            let status = Command::new(env::current_exe()?)
                .args(["delivery", "--submit", &r.id, &id])
                .env("RALLY_SESSION_ID", &r.origin.session)
                .env("RALLY_MANAGED_SESSION_MODE", "persistent")
                .stdin(Stdio::null())
                .status()?;
            if !status.success() {
                eprintln!("Deferred peer submission {id}")
            }
        }
    } else {
        save(&pair.dir.join("offer.json"), &packet)?;
    }
    Ok(())
}

// One SSH direction carries both queues. The command is constant except for
// validated absolute installation paths. Peer data travels only on stdin.
fn exchange(pair: &Pair, host: &str) -> Outcome<()> {
    let bin = env::var("RALLY_DELIVERY_PEER_BIN")?;
    let root = pair
        .cfg
        .peer_root
        .as_ref()
        .and_then(|p| p.to_str())
        .ok_or("missing peer root")?;
    let safe = |s: &str| {
        s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
    };
    if !safe(host)
        || host.starts_with('-')
        || host.is_empty()
        || [root, &bin]
            .iter()
            .any(|p| !p.starts_with('/') || !p.split('/').all(|s| safe(s) && s != ".."))
    {
        return Err("invalid SSH route".into());
    }
    let offer = pair.offer()?;
    let mut child = Command::new("/usr/bin/ssh")
        .args([
            "-T",
            "-oBatchMode=yes",
            "-oForwardAgent=no",
            "-oStrictHostKeyChecking=yes",
            "-oConnectTimeout=5",
            "-oServerAliveInterval=5",
            "-oServerAliveCountMax=2",
            host,
        ])
        .arg(format!("cd {root} && exec {bin} delivery --exchange"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdin = child.stdin.take().expect("pipe");
    let stdout = child.stdout.take().expect("pipe");
    let writer = thread::spawn(move || serde_json::to_writer(stdin, &offer));
    let reader = thread::spawn(move || load::<Packet>(stdout).map_err(|e| e.to_string()));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("peer exchange timed out".into());
        }
        thread::sleep(Duration::from_millis(50));
    };
    if !status.success() {
        return Err("peer connection unavailable".into());
    }
    writer.join().map_err(|_| "peer writer failed")??;
    let packet = reader.join().map_err(|_| "peer reader failed")??;
    peer_ready()?;
    pair.receive(packet)
}

// Check the bundle that actually runs this service. The current pointer can
// already name a newer release while launchd is recycling the old process.
fn peer_ready() -> Outcome<()> {
    let base = PathBuf::from(env::var_os("HOME").ok_or("no home")?).join(".local/lib/rally-point");
    if ["pair.json", "desired.json", "pair-lease.json"].iter().all(|name| {
        matches!(fs::symlink_metadata(base.join(name)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    }) {
        return Ok(());
    }
    let exe = env::current_exe()?.canonicalize()?;
    if exe.parent().and_then(Path::parent) == Some(base.canonicalize()?.as_path())
        && Command::new("/usr/bin/python3")
            .arg("-IB")
            .arg(exe.with_file_name("pair.py"))
            .arg("ready")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()?
            .success()
    {
        return Ok(());
    }
    Err("Waiting for matching Rally releases".into())
}

pub(super) fn run(args: &[String]) -> Outcome<()> {
    if matches!(args,[a] if a=="--help") {
        println!("rally delivery --json   Run the enrolled room's automatic delivery service");
        return Ok(());
    }
    let pair = Pair::open()?;
    match args {
        [a] if a == "--exchange" => {
            if pair.cfg.peer.is_some() || env::var_os("SSH_CONNECTION").is_none() {
                return Err("exchange requires the passive room over SSH".into());
            }
            peer_ready()?;
            let packet = load(std::io::stdin().lock())?;
            peer_ready()?;
            pair.receive(packet)?;
            serde_json::to_writer(std::io::stdout().lock(), &pair.offer()?)?;
            return Ok(());
        }
        [a, source, id] if a == "--submit" => {
            let peer = pair.incoming()?;
            let r = peer
                .requests
                .iter()
                .find(|r| &r.id == source)
                .ok_or("request no longer active")?;
            let hash = format!("delivery:digest={}", digest(&serde_json::to_vec(r)?));
            if !with_room(|room| {
                Ok(room
                    .facts_by_event_id(id)?
                    .iter()
                    .any(|f| f.evidence.contains(&hash)))
            })? {
                return Err("unmatched import".into());
            }
            peer_ready()?;
            delivery_local::deliver(&r.sender, &r.target, id, &r.receiver.binding)?;
            return Ok(());
        }
        [a] if a == "--json" => (),
        _ => return Err("usage: rally delivery --json".into()),
    }
    let lock = fs::File::create(pair.dir.join("service.lock"))?;
    lock.try_lock()?;
    let floor_path = pair.dir.join("floor.json");
    let floor = if floor_path.exists() {
        load(fs::File::open(floor_path)?)?
    } else {
        let value = with_room(|room| Ok(room.snapshot()?.max_seq))?;
        save(&floor_path, &value)?;
        value
    };
    let host = &pair.cfg.peer;
    let mut next = Instant::now();
    let mut backoff = 1;
    let mut idle = true;
    println!(
        "{}",
        json!({"event":"delivery_ready","floor":floor,"machine":pair.cfg.local})
    );
    loop {
        let sessions = match delivery_local::registrations() {
            Ok(s) => s,
            Err(err) => {
                eprintln!("registration: {err}");
                thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        if let Err(e) = delivery_local::tick(floor, &sessions) {
            eprintln!("local delivery: {e}")
        }
        if !pair.cfg.remote.is_empty() && peer_ready().is_ok() {
            if let Err(e) = sync_room(&pair, floor, &sessions) {
                eprintln!("peer delivery: {e}")
            }
            if idle && !sessions.is_empty() {
                next = Instant::now();
            }
            idle = sessions.is_empty();
            if let Some(host) = host
                && Instant::now() >= next
            {
                match exchange(&pair, host) {
                    Ok(()) => {
                        backoff = if pair.offer().is_ok_and(|p| {
                            p.endpoints.is_empty() && p.requests.is_empty() && p.receipts.is_empty()
                        }) {
                            30
                        } else {
                            1
                        }
                    }
                    Err(e) => {
                        eprintln!("peer sync: {e}");
                        backoff = (backoff * 2).min(60);
                    }
                }
                next = Instant::now() + Duration::from_secs(backoff);
            }
        }
        thread::sleep(Duration::from_secs(if sessions.is_empty() {
            10
        } else {
            2
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pair() -> Pair {
        Pair {
            dir: "/unused".into(),
            root: "/local".into(),
            cfg: Config {
                local: "a".into(),
                remote: "b".into(),
                peer_root: Some("/remote".into()),
                peer: None,
            },
        }
    }
    fn incoming() -> Packet {
        Packet {
            version: 1,
            from: "b".into(),
            to: "a".into(),
            root: "/remote".into(),
            destination: "/local".into(),
            endpoints: BTreeMap::new(),
            requests: vec![],
            receipts: vec![],
        }
    }
    #[test]
    fn both_roots_and_machine_labels_are_mandatory() {
        assert!(pair().accepts(&incoming()));
        for key in ["root", "destination", "from", "to"] {
            let mut p = serde_json::to_value(incoming()).unwrap();
            p[key] = json!("/wrong");
            assert!(!pair().accepts(&serde_json::from_value(p).unwrap()));
        }
        assert!(!pair().accepts(&Packet {
            version: 2,
            ..incoming()
        }));
    }
    #[test]
    fn pinned_route_survives_offline_but_cannot_follow_a_new_pane() {
        let mut peer = incoming();
        let local = Packet {
            from: "a".into(),
            to: "b".into(),
            root: "/local".into(),
            destination: "/remote".into(),
            ..incoming()
        };
        let endpoint = |s: &str| Endpoint {
            session: s.to_string(),
            binding: format!("binding-{s}"),
        };
        let tx = endpoint("t");
        let rx = endpoint("r");
        let pin = pin("b", Path::new("/remote"), &rx);
        let marker = serde_json::to_string(&(pin, &tx, &rx)).unwrap();
        let mut fact = Fact {
            kind: FactKind::Handoff,
            event_id: "fact_1".into(),
            tool: Some("codex:t".into()),
            target: Some("cursor:r".into()),
            from_session_id: Some(managed_protocol_session_id("t", "codex:t")),
            evidence: vec![format!("delivery:peer={marker}")],
            ..Default::default()
        };
        let original = request(&fact, &local, &peer).unwrap();
        assert_eq!(original.receiver, rx);
        peer.endpoints.insert(
            "cursor:r".into(),
            Endpoint {
                binding: "reused".into(),
                ..rx
            },
        );
        assert_ne!(
            request(&fact, &local, &peer).unwrap().receiver,
            peer.endpoints["cursor:r"]
        );
        peer.root = "/other".into();
        assert!(request(&fact, &local, &peer).is_none());
        peer.root = "/remote".into();
        fact.from_session_id = Some("wrong".into());
        assert!(request(&fact, &local, &peer).is_none());
        fact.from_session_id = Some(managed_protocol_session_id("t", "codex:t"));
        fact.evidence.clear();
        assert!(request(&fact, &local, &peer).is_none());
    }
    #[test]
    fn rejects_oversized_and_truncated_input() {
        assert!(load::<Packet>(std::io::repeat(b' ')).is_err());
        assert!(load::<Packet>(&b"{"[..]).is_err());
    }
}
