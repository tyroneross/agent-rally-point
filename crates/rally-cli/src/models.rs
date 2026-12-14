// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr <46267523+tyroneross@users.noreply.github.com>
// SPDX-License-Identifier: Apache-2.0

//! Provider-specific boundaries for a single managed launch. Only provider
//! metadata can establish an observation. Never parse the answer for an ID.

use crate::backends::{AgentSpec, ManagedSession, with_codex_identity};
use crate::error::{RallyError, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub(crate) struct ModelEvidence {
    pub(crate) requested: Option<String>,
    observed: Option<String>,
    source: Option<String>,
    status: String,
}

impl ModelEvidence {
    pub(crate) fn launch(agent: &AgentSpec, task: bool) -> Option<Self> {
        (task || agent.model.is_some()).then(|| Self {
            requested: agent.model.clone(),
            observed: None,
            source: None,
            status: "unverified".into(),
        })
    }

    fn observe(&mut self, agent: &str, id: &str, source: &str) {
        // Display labels, context suffixes, and unfamiliar metadata are not
        // safe identifiers. Leave the answer usable and the model unverified.
        if !valid_id(id) {
            return;
        }
        self.observed = Some(id.into());
        self.source = Some(source.into());
        self.status = match self.requested.as_deref() {
            None => "observed",
            Some(request) if request == id => "matched",
            Some(request) if agent == "claude" => claude_status(request, id),
            Some(name) if agent == "ollama" && id == format!("{name}:latest") => "alias",
            Some(_) => "mismatch",
        }
        .into();
    }

    pub(crate) fn evidence(&self) -> Vec<String> {
        let mut fields = vec![format!("model_status:{}", self.status)];
        for (key, value) in [
            ("requested_model", &self.requested),
            ("observed_model", &self.observed),
            ("model_source", &self.source),
        ] {
            if let Some(value) = value {
                fields.push(format!("{key}:{value}"));
            }
        }
        fields
    }
}

fn claude_status(request: &str, observed: &str) -> &'static str {
    // Dated snapshots and deployment aliases cannot be compared literally.
    // Only reject a known family or version conflict.
    for family in ["opus", "sonnet", "haiku", "fable"] {
        let prefix = format!("claude-{family}-");
        if observed.starts_with(&prefix) {
            if request == family {
                return "alias";
            }
            if observed.starts_with(&format!("{request}-"))
                || request.starts_with(&format!("{observed}-"))
            {
                return "unverified";
            }
            if matches!(request, "opus" | "sonnet" | "haiku" | "fable")
                || request.starts_with("claude-")
            {
                return "mismatch";
            }
        }
    }
    "unverified"
}

fn valid_id(id: &str) -> bool {
    id.len() <= 256
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
        && !id.split('/').any(|part| matches!(part, "" | "." | ".."))
}

pub(crate) fn validate(agent: &str, id: &str) -> Result<()> {
    if !valid_id(id) {
        return Err(RallyError::Usage("Use a model ID of up to 256 bytes starting with a letter or digit. Allowed punctuation is . _ - / :".into()));
    }
    if agent == "ollama" {
        let name = id.to_ascii_lowercase();
        if name.ends_with(":cloud") || name.ends_with("-cloud") || name.starts_with("ollama.com/") {
            return Err(RallyError::Usage(
                "Ollama requires a local model. Cloud models are unsupported.".into(),
            ));
        }
    }
    Ok(())
}

// Never consult curlrc, proxies, redirects or a remote OLLAMA_HOST. The chat
// endpoint does not pull missing models and reports the model for this request.
fn ollama_command(endpoint: &str, timeout: &str) -> Vec<String> {
    cmd![
        "curl",
        "--disable",
        "--silent",
        "--fail",
        "--noproxy",
        "*",
        "--max-time",
        timeout,
        "--header",
        "Content-Type: application/json",
        "--data-binary",
        "@-",
        format!("http://127.0.0.1:11434/api/{endpoint}")
    ]
}

pub(crate) fn ollama_chat_command() -> Vec<String> {
    ollama_command("chat", "0")
}

pub(crate) fn check_local(id: &str) -> Result<()> {
    if let Some(host) = std::env::var_os("OLLAMA_HOST")
        && !matches!(
            host.to_str(),
            Some(
                "" | "localhost"
                    | "127.0.0.1"
                    | "localhost:11434"
                    | "127.0.0.1:11434"
                    | "http://localhost:11434"
                    | "http://127.0.0.1:11434"
            )
        )
    {
        return Err(RallyError::Usage(
            "Ollama requires the default loopback endpoint. Check OLLAMA_HOST.".into(),
        ));
    }
    let response = invoke(
        &ollama_command("show", "5"),
        json!({"model": id}).to_string().as_bytes(),
        false,
    )?;
    let metadata: Value = serde_json::from_slice(&response.data).unwrap_or_default();
    if response.code != 0 || !local_completion(&metadata) {
        return Err(RallyError::Command(format!(
            "Cannot confirm a local Ollama chat model for {id}. Check ollama list and the local server."
        )));
    }
    Ok(())
}

fn local_completion(metadata: &Value) -> bool {
    metadata.get("error").is_none()
        && metadata.get("remote_model").is_none()
        && metadata.get("remote_host").is_none()
        && metadata["details"]["parameter_size"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        && metadata["capabilities"]
            .as_array()
            .is_some_and(|a| a.iter().any(|item| item == "completion"))
}

struct ProviderOutput {
    code: u8,
    data: Vec<u8>,
    diagnostics: Vec<u8>,
}

// Keep draining after the cap so the child can finish and release its lease.
fn capture(mut stream: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    io::copy(&mut stream, &mut io::sink())?;
    Ok(bytes)
}

const MAX_RESULT: u64 = 16 * 1024 * 1024;

// A provider can leave a descendant holding an inherited descriptor. Bound
// the drain *after* the provider exits, without limiting a legitimate turn.
fn drain(stream: impl Read + Send + 'static, limit: u64) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(capture(stream, limit));
    });
    rx
}

fn finish_drain(rx: mpsc::Receiver<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    rx.recv_timeout(Duration::from_secs(2))
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "provider pipe remained open"))?
}

/// Drain both pipes concurrently with the private stdin write. Neither raw
/// diagnostics nor tool traces belong in the pane, facts or final answer.
fn invoke(argv: &[String], input: &[u8], codex: bool) -> Result<ProviderOutput> {
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(if codex { Stdio::null() } else { Stdio::piped() })
        .stderr(Stdio::piped())
        .spawn()
        .map_err(RallyError::io(format!("start {}", argv[0])))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stderr = drain(child.stderr.take().expect("piped stderr"), 64 * 1024);
    let stdout = child.stdout.take().map(|s| drain(s, MAX_RESULT));
    let write = stdin.write_all(input);
    drop(stdin);
    if write.is_err() {
        // Give an early provider rejection time to publish its own exit code.
        // A process which just closed stdin and kept running must be reaped.
        std::thread::sleep(Duration::from_millis(50));
        if !matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.kill();
        }
    }
    let status = child.wait().map_err(RallyError::io("wait for provider"))?;
    let code = status.code().unwrap_or(1).clamp(0, 255) as u8;
    let out = stdout.map(finish_drain).transpose();
    let err = finish_drain(stderr);
    if code == 0 {
        write.map_err(RallyError::io("send task input"))?;
    }
    // Preserve a nonzero native exit even when a descendant kept a pipe.
    let data = match out {
        Ok(data) => data.unwrap_or_default(),
        Err(error) if code == 0 => return Err(RallyError::io("read provider response")(error)),
        Err(_) => Vec::new(),
    };
    // A missing diagnostic stream only removes optional model or error evidence.
    let diagnostics = err.unwrap_or_default();
    Ok(ProviderOutput {
        code,
        data,
        diagnostics,
    })
}

#[derive(Clone, Copy)]
pub(crate) struct TaskOutcome {
    pub(crate) exit_code: u8,
    pub(crate) process_code: Option<u8>,
    pub(crate) failure: Option<&'static str>,
}

impl TaskOutcome {
    pub(crate) fn failed(reason: &'static str) -> Self {
        Self {
            exit_code: 1,
            process_code: None,
            failure: Some(reason),
        }
    }
}

// Emit only fixed categories. Never carry raw provider text into receipts.
fn failure_class(bytes: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    for (class, patterns) in [
        (
            "auth",
            &[
                "sign in",
                "log in",
                "not logged in",
                "unauthenticated",
                "authentication required",
                "invalid api key",
            ][..],
        ),
        (
            "model_rejected",
            &[
                "model is not supported",
                "unknown model",
                "model not found",
                "invalid model",
                "unsupported model",
            ],
        ),
        (
            "unreachable",
            &[
                "connection refused",
                "failed to connect",
                "could not resolve host",
            ],
        ),
        ("timeout", &["timed out", "deadline exceeded"]),
    ] {
        if patterns.iter().any(|p| text.contains(p)) {
            return Some(class);
        }
    }
    None
}

// Only inspect explicit provider error fields, never the assistant answer.
fn structured_failure(data: &[u8]) -> Option<&'static str> {
    let last = data.rsplit(|b| *b == b'\n').find(|line| !line.is_empty())?;
    let v: Value = serde_json::from_slice(last).ok()?;
    let error = v["error"]
        .as_str()
        .or_else(|| v["result"]["error"].as_str())
        .or_else(|| {
            if v["is_error"] == true {
                v["result"].as_str()
            } else {
                None
            }
        })?;
    failure_class(error.as_bytes())
}

fn task_input(agent: &AgentSpec, prompt: &str) -> String {
    match agent.agent.as_str() {
        "antigravity" => format!("{}\n", json!({"event":"user","message":{"content":prompt}})),
        "ollama" => json!({"model":agent.model,"stream":false,
            "messages":[{"role":"user","content":prompt}]})
        .to_string(),
        _ => prompt.to_owned(),
    }
}

pub(crate) fn run_task(
    session: &mut ManagedSession,
    prompt: &str,
    path: &Path,
) -> Result<TaskOutcome> {
    let requested = session.model.as_ref().and_then(|m| m.requested.clone());
    let agent = AgentSpec::from_name(&session.agent)?.with_model(requested)?;
    // A legacy descriptor can lack model metadata. Always start unverified.
    session.model = ModelEvidence::launch(&agent, true);
    let model = session.model.as_mut().expect("task evidence");
    let argv = with_codex_identity(
        agent.task_command_line(path)?,
        &[
            ("RALLY_SESSION_ID", &session.session_id),
            ("RALLY_AGENT_ID", &session.session_id),
            ("RALLY_TOOL_ID", &session.tool),
            ("RALLY_MANAGED_SESSION_MODE", "task"),
        ],
    );
    #[cfg(debug_assertions)]
    let argv = {
        let mut argv = argv;
        if let Some(bin) = std::env::var_os("RALLY_TASK_AGENT_BIN").filter(|s| !s.is_empty()) {
            argv[0] = bin.to_string_lossy().into_owned();
        }
        argv
    };
    // Recheck inside the worker. A backend can have a different environment
    // than its launcher, and the model may have disappeared during admission.
    if agent.agent == "ollama" {
        agent.preflight(true)?;
    }
    let slot = fs::symlink_metadata(path).map_err(RallyError::io("inspect private task result"))?;
    if !slot.is_file() || slot.len() != 0 {
        return Err(RallyError::Command(
            "Missing or stale task result slot".into(),
        ));
    }
    let codex = agent.agent == "codex";
    let response = invoke(&argv, task_input(&agent, prompt).as_bytes(), codex)?;
    let mut outcome = TaskOutcome {
        exit_code: response.code,
        process_code: Some(response.code),
        failure: None,
    };
    if response.code != 0 {
        let class = if agent.agent == "ollama" && response.code == 7 {
            "unreachable"
        } else {
            // Codex stderr also contains telemetry warnings and echoed input.
            let errors = String::from_utf8_lossy(&response.diagnostics);
            let summary = if codex {
                errors
                    .lines()
                    .filter(|l| l.starts_with("ERROR:") || l.starts_with("error:"))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                errors.into_owned()
            };
            failure_class(summary.as_bytes())
                .or_else(|| structured_failure(&response.data))
                .unwrap_or("provider")
        };
        outcome.failure = Some(class);
        return Ok(outcome);
    }
    let answer = if codex {
        if let Some(id) = codex_header(&String::from_utf8_lossy(&response.diagnostics)) {
            model.observe("codex", id, "codex-exec-header");
        }
        fs::read_to_string(path).map_err(RallyError::io("read Codex final response"))
    } else if response.data.len() as u64 > MAX_RESULT {
        outcome.exit_code = 1;
        outcome.failure = Some("output_limit");
        return Ok(outcome);
    } else {
        parse_answer(&agent.agent, &response.data, model)
    };
    match answer {
        _ if model.status == "mismatch" => outcome.failure = Some("model_mismatch"),
        Ok(text) if !text.trim().is_empty() => {
            if !codex {
                crate::create_private_file(path, text.as_bytes(), false)?;
            }
        }
        _ => outcome.failure = Some(structured_failure(&response.data).unwrap_or("invalid_result")),
    }
    if outcome.failure.is_some() {
        outcome.exit_code = 1;
    }
    Ok(outcome)
}

// Only the delimited startup header is metadata. Codex may echo arbitrary
// user text and command output on the same stream afterwards.
fn codex_header(stderr: &str) -> Option<&str> {
    let mut lines = stderr
        .lines()
        .take_while(|s| !matches!(*s, "user" | "codex" | "exec"))
        .skip_while(|s| !s.starts_with("OpenAI Codex v"));
    lines.next()?;
    if lines.next()? != "--------" {
        return None;
    }
    let mut id = None;
    for line in lines.take(32) {
        if line == "--------" {
            return id;
        }
        if let Some(value) = line.strip_prefix("model: ") {
            id = Some(value.trim());
        }
    }
    None
}

fn invalid_result() -> RallyError {
    RallyError::Command("Provider returned no valid final answer".into())
}

fn parse_answer(agent: &str, data: &[u8], model: &mut ModelEvidence) -> Result<String> {
    let value: Value = if agent == "antigravity" {
        let mut result = None;
        for line in data.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
            let event: Value = serde_json::from_slice(line).map_err(|_| invalid_result())?;
            if result.is_some() {
                return Err(invalid_result());
            }
            match event["event"].as_str() {
                Some("init") => {
                    if let Some(id) = event["init"]["model"].as_str() {
                        if model.observed.is_some() {
                            return Err(invalid_result());
                        }
                        model.observe(agent, id, "agy-init");
                    }
                }
                Some("result") => result = Some(event["result"].clone()),
                _ => {}
            }
        }
        result.ok_or_else(invalid_result)?
    } else {
        serde_json::from_slice(data).map_err(|_| invalid_result())?
    };
    if !value["error"].is_null() && value["error"] != "" {
        return Err(invalid_result());
    }
    let answer = match agent {
        "claude"
            if value["type"] == "result"
                && value["subtype"] == "success"
                && value["is_error"] == false =>
        {
            if let Some(usage) = value["modelUsage"].as_object().filter(|u| u.len() == 1) {
                let (key, metadata) = usage.iter().next().unwrap();
                model.observe(
                    agent,
                    metadata["canonicalModel"].as_str().unwrap_or(key),
                    "claude-model-usage",
                );
            }
            &value["result"]
        }
        "antigravity" if value["status"] == "SUCCESS" => &value["response"],
        "ollama" if value["done"] == true && value["message"]["role"] == "assistant" => {
            let id = value["model"].as_str().ok_or_else(invalid_result)?;
            model.observe(agent, id, "ollama-chat");
            &value["message"]["content"]
        }
        _ => return Err(invalid_result()),
    };
    answer
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(invalid_result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(host: &str, model: &str) -> AgentSpec {
        AgentSpec::from_name(host)
            .unwrap()
            .with_model(Some(model.into()))
            .unwrap()
    }

    #[test]
    fn provider_arguments_are_literal_and_keep_codex_separator() {
        let id = "team/model-3.8:27b";
        let path = Path::new("private file");
        let name = "worker 'one'";
        for (host, interactive, task) in [
            (
                "claude_code",
                vec!["claude", "--name", name, "--model", id],
                vec![
                    "claude",
                    "--print",
                    "--no-session-persistence",
                    "--output-format",
                    "json",
                    "--model",
                    id,
                ],
            ),
            (
                "codex",
                vec!["codex", "--model", id],
                vec![
                    "codex",
                    "exec",
                    "--output-last-message",
                    "private file",
                    "--model",
                    id,
                    "--",
                    "-",
                ],
            ),
            (
                "agy",
                vec!["agy", "--model", id],
                vec![
                    "agy",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--disable-slash-commands",
                    "--model",
                    id,
                ],
            ),
            (
                "ollama",
                vec![
                    "env",
                    "OLLAMA_HOST=http://127.0.0.1:11434",
                    "ollama",
                    "run",
                    id,
                ],
                vec![
                    "curl",
                    "--disable",
                    "--silent",
                    "--fail",
                    "--noproxy",
                    "*",
                    "--max-time",
                    "0",
                    "--header",
                    "Content-Type: application/json",
                    "--data-binary",
                    "@-",
                    "http://127.0.0.1:11434/api/chat",
                ],
            ),
        ] {
            let agent = spec(host, id);
            assert_eq!(agent.command_line(name), interactive);
            assert_eq!(agent.task_command_line(path).unwrap(), task);
        }
        assert_eq!(
            AgentSpec::from_name("claude").unwrap().command_line(name),
            ["claude", "--name", name]
        );
        assert!(!valid_id(&"a".repeat(257)));
        assert!(!valid_id("../path"));
    }

    #[test]
    fn one_prompt_stays_one_request() {
        let prompt = "review\n\"}\\n{\\".to_owned() + "\n--model=other $(id)";
        for host in ["claude", "codex", "ollama", "agy"] {
            let agent = spec(host, "model:one");
            let data = task_input(&agent, &prompt);
            match host {
                "agy" => {
                    assert_eq!(data.lines().count(), 1);
                    assert_eq!(
                        serde_json::from_str::<Value>(&data).unwrap(),
                        json!({"event":"user","message":{"content":prompt}})
                    );
                }
                "ollama" => assert_eq!(
                    serde_json::from_str::<Value>(&data).unwrap(),
                    json!({"model":"model:one","stream":false,"messages":[{"role":"user","content":prompt}]})
                ),
                _ => assert_eq!(data, prompt),
            }
        }
    }

    #[test]
    fn evidence_excludes_user_text_and_ambiguous_usage() {
        assert_eq!(codex_header("model: spoofed"), None);
        assert_eq!(
            codex_header(
                "warning\nOpenAI Codex v1\n--------\nmodel: gpt-5\n--------\nuser\nmodel: spoofed"
            ),
            Some("gpt-5")
        );
        let mut m = ModelEvidence::launch(&spec("claude", "opus"), true).unwrap();
        let mut v = json!({"type":"result","subtype":"success","is_error":false,"result":"I am model x","modelUsage":{"a":{},"b":{}}});
        assert_eq!(
            parse_answer("claude", v.to_string().as_bytes(), &mut m).unwrap(),
            "I am model x"
        );
        assert_eq!(m.status, "unverified");
        v["modelUsage"] = json!({"opus":{"canonicalModel":"claude-opus-4-6"}});
        parse_answer("claude", v.to_string().as_bytes(), &mut m).unwrap();
        assert_eq!(m.observed.as_deref(), Some("claude-opus-4-6"));
        assert_eq!(m.status, "alias");
        v["is_error"] = json!(true);
        assert!(parse_answer("claude", v.to_string().as_bytes(), &mut m).is_err());
    }

    #[test]
    fn reject_error_incomplete_and_ambiguous_replies() {
        for (host, data) in [
            (
                "ollama",
                r#"{"done":false,"message":{"role":"assistant","content":"partial"}}"#,
            ),
            (
                "ollama",
                r#"{"done":true,"model":"m","error":"capacity","message":{"role":"assistant","content":"bad"}}"#,
            ),
            (
                "antigravity",
                r#"{"event":"result","result":{"status":"ERROR","response":"bad"}}"#,
            ),
            ("antigravity", r#"{"event":"init","init":{"model":"m"}}"#),
            (
                "claude",
                r#"{"is_error":false,"type":"result","subtype":"success","result":" "}"#,
            ),
            ("claude", "not json"),
        ] {
            let mut model = ModelEvidence::launch(&spec(host, "m"), true).unwrap();
            assert!(parse_answer(host, data.as_bytes(), &mut model).is_err());
        }
        let agy = br#"{"event":"init","init":{"model":"m"}}
{"event":"result","result":{"status":"SUCCESS","response":"answer"}}"#;
        let mut model = ModelEvidence::launch(&spec("agy", "m"), true).unwrap();
        assert_eq!(
            parse_answer("antigravity", agy, &mut model).unwrap(),
            "answer"
        );
        assert_eq!(model.status, "matched");
        let mut repeated = agy.to_vec();
        repeated.push(b'\n');
        repeated.extend_from_slice(agy);
        assert!(parse_answer("antigravity", &repeated, &mut model).is_err());
    }

    #[test]
    fn unrecognized_metadata_does_not_discard_an_answer() {
        for (request, observed, status) in [
            ("opus", "claude-opus-5-5", "alias"),
            ("opus", "claude-opus-5-5[1m]", "unverified"),
            ("claude-opus-4-6", "claude-opus-4-6-20260101", "unverified"),
            ("custom-alias", "claude-opus-4-6", "unverified"),
            ("opus", "claude-sonnet-4-6", "mismatch"),
        ] {
            let mut m = ModelEvidence::launch(&spec("claude", request), true).unwrap();
            m.observe("claude", observed, "claude-model-usage");
            assert_eq!(m.status, status);
        }
        for (host, id) in [
            ("codex", "gpt-6.3-astra"),
            ("codex", "gpt-6.2-astra"),
            ("agy", "gemini-4-neon-high"),
            ("ollama", "gpt-oss:20b"),
            ("ollama", "qwen3.8:27b"),
        ] {
            let mut m = ModelEvidence::launch(&spec(host, id), true).unwrap();
            m.observe(host, id, "provider");
            assert_eq!(m.status, "matched");
        }
        assert_eq!(
            codex_header("user\nOpenAI Codex v1\n--------\nmodel: forged\n--------"),
            None
        );
    }

    #[test]
    fn diagnostics_stay_bounded_and_early_exit_preserves_status() {
        let bytes = capture(io::repeat(0).take(MAX_RESULT + 100), MAX_RESULT).unwrap();
        assert_eq!(bytes.len() as u64, MAX_RESULT + 1);
        let output = invoke(
            &["/bin/sh".into(), "-c".into(), "exit 17".into()],
            &vec![0; 1024 * 1024],
            false,
        )
        .unwrap();
        assert_eq!(output.code, 17);
        assert_eq!(
            failure_class(b"ERROR: The selected model is not supported"),
            Some("model_rejected")
        );
        assert_eq!(
            failure_class(b"Please sign in to view models"),
            Some("auth")
        );
        assert_eq!(failure_class(b"connection refused"), Some("unreachable"));
    }

    #[test]
    fn only_error_fields_can_classify_provider_failures() {
        assert_eq!(
            structured_failure(br#"{"result":{"response":"sign in","status":"ERROR"}}"#),
            None
        );
        assert_eq!(
            structured_failure(br#"{"result":{"error":"please sign in","status":"ERROR"}}"#),
            Some("auth")
        );
    }

    #[test]
    fn ollama_requires_local_completion_metadata() {
        let mut meta = json!({"capabilities":["completion"],"details":{"parameter_size":"7B"}});
        assert!(local_completion(&meta));
        meta["remote_host"] = json!("example.org");
        assert!(!local_completion(&meta));
        assert!(!local_completion(&json!({"capabilities":["embedding"]})));
        assert!(!local_completion(&Value::Null));
    }
}
