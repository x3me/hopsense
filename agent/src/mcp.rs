//! `hopsense-agent mcp`: this computer's own measurements for an AI
//! assistant, over the Model Context Protocol (decided
//! 2026-10-05). A person asks Claude Code, Claude Desktop, ChatGPT's
//! desktop app, Cursor or a local model about their connection, and the
//! answer comes from this machine's own history, never from HopSense's
//! servers. Setting it up is one line:
//! `claude mcp add -s user hopsense -- hopsense-agent mcp` (`-s user` so it
//! serves every folder, not only the one it was added in).
//!
//! Three rules make it safe to hand to any of them:
//!
//! * **stdio only.** Newline-delimited JSON-RPC 2.0 on stdin and stdout,
//!   anything else on stderr. The agent never listens on a socket and nor
//!   does this: no HTTP transport, no port.
//! * **read-only, but for one request.** Nothing in the state directory is
//!   created, written or migrated; no identity is minted, the agent's lock
//!   is not taken and nothing is sent anywhere. The history is opened with
//!   `Store::open_read_only`, beside a running agent or with none. The one
//!   exception is `run_speed_check` (decided 2026-10-06: a speed
//!   check asked for through the MCP server): it leaves the
//!   panel's own request file for the running agent, which runs the check.
//! * **bounded.** A line is read up to [`MAX_LINE_BYTES`], and every tool
//!   caps its rows and its characters and says when it left some out.
//!
//! The protocol is small enough to keep here rather than take an SDK and
//! the async runtime it brings into an agent that has none: `initialize`,
//! `ping`, `tools/list` and `tools/call`, the notifications (never
//! answered), and method-not-found for everything else. The tools, and
//! how each reads the agent's files, are in `tools.rs`.
//!
//! On Windows the agent is a GUI-subsystem program, which runs with no
//! console. An assistant starts it with pipes as its standard handles, and
//! `main` does not attach to the parent's console for this command, so
//! nothing can put the console in place of those pipes
//! (`tests/mcp_cli.rs` drives the binary over pipes on every platform).

pub(crate) mod clock;
pub(crate) mod tools;

#[cfg(test)]
mod tests;

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::daemon::AGENT_VERSION;

/// The protocol versions this server speaks, newest first. A client asking
/// for one of them gets it; any other gets the newest, and decides.
pub const PROTOCOL_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

/// The longest line read. A request is a few hundred bytes; past this a
/// line is read to its end, dropped, and answered with a parse error.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// The longest method name repeated back in an error.
const MAX_ECHO_CHARS: usize = 100;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// What the client's model reads once, when the server is connected.
///
/// It says what the agent itself sends: asked "does HopSense send my data
/// anywhere?", an assistant read "they change nothing and send nothing
/// anywhere" and answered no, of an agent that uploads every minute to the
/// service it is enrolled with (2026-10-06).
const INSTRUCTIONS: &str = "HopSense measures this computer's internet connection continuously, \
from this computer, and keeps seven days of it here. The tools read that history and the \
agent's live reading, and they send nothing anywhere, except `run_speed_check`, which asks \
the agent to run one speed check now. The agent itself, apart from these tools, uploads a \
summary of each minute to the HopSense service this computer is enrolled with, when it is \
enrolled: `status` says which service, or that it measures on its own. That service is \
where the computer is enrolled, not necessarily the provider of the network it is on; no \
tool names a network or its provider. Start with `status`. The path is split into legs: \
this computer to its router (the Wi-Fi or the cable), past the router (the provider's \
network and the internet beyond it), split at the provider's edge when the provider \
measures one, and the whole trip to the internet. Networks are `n1`, `n2`, … numbered as \
the agent first measured each, and a network keeps its number in every answer for as long \
as the history holds it. Times are ISO 8601 on this \
computer's clock. A stretch nobody measured is said as a gap and never filled in, and a \
figure that could not be measured is left out rather than given as zero.";

/// The moment a tool call reads the files at: the wall clock and this
/// computer's offset from UTC, from one place so a test can fix both.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    pub t: f64,
    pub tz_offset_s: i32,
}

pub struct Server {
    state_dir: PathBuf,
    clock: Box<dyn FnMut() -> Now>,
    /// The version agreed in `initialize`; the newest until then.
    version: &'static str,
    /// The longest answer a tool gives, in characters.
    max_chars: usize,
    /// How long `run_speed_check` waits for its check.
    check_wait: std::time::Duration,
}

/// Serve the process's own stdin and stdout until the client closes stdin.
/// Logs go to stderr only: on Linux and Windows the agent's log file is in
/// the state directory, which this command never writes.
pub fn serve_stdio(state_dir: &Path, log_level: Option<&str>) -> i32 {
    crate::logger::init(log_level.unwrap_or("warn"), None);
    log::info!("mcp: serving {}", state_dir.display());
    let mut server = Server::new(state_dir, || Now {
        t: hopsense_core::probe::wall_now(),
        tz_offset_s: hopsense_core::platform::tz_offset_s().unwrap_or(0),
    });
    let stdin = io::stdin();
    let stdout = io::stdout();
    match server.serve(&mut stdin.lock(), &mut stdout.lock()) {
        Ok(()) => 0,
        Err(e) => {
            // The client went away mid-answer: nothing is left to tell it.
            log::info!("mcp: {e}");
            1
        }
    }
}

/// One line of input.
enum Line {
    Eof,
    Text(Vec<u8>),
    TooLong,
}

/// A line without its newline, never holding more than `max` bytes: a
/// longer one is read to its end and dropped.
fn read_line(input: &mut impl BufRead, max: usize) -> io::Result<Line> {
    let mut out = Vec::new();
    let mut too_long = false;
    loop {
        let buf = match input.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(if too_long {
                Line::TooLong
            } else if out.is_empty() {
                Line::Eof
            } else {
                // A last line with no newline after it is still a line.
                Line::Text(out)
            });
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let chunk = &buf[..newline.unwrap_or(buf.len())];
        if !too_long {
            if out.len() + chunk.len() > max {
                too_long = true;
                out = Vec::new();
            } else {
                out.extend_from_slice(chunk);
            }
        }
        let used = newline.map_or(buf.len(), |i| i + 1);
        input.consume(used);
        if newline.is_some() {
            return Ok(if too_long {
                Line::TooLong
            } else {
                Line::Text(out)
            });
        }
    }
}

/// One message on one line: `serde_json` escapes every control character
/// inside a string, so the line holds no newline but its last.
fn send(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(io::Error::other)?;
    line.push(b'\n');
    output.write_all(&line)?;
    output.flush()
}

fn reply(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn fail(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// A method name as an error repeats it: cut, so a long one cannot make
/// the answer long.
fn echo(method: &str) -> String {
    let mut out: String = method.chars().take(MAX_ECHO_CHARS).collect();
    if method.chars().count() > MAX_ECHO_CHARS {
        out.push('\u{2026}');
    }
    out
}

/// The newest version this server speaks that is `asked`, else the newest.
fn negotiate(asked: Option<&str>) -> &'static str {
    PROTOCOL_VERSIONS
        .iter()
        .copied()
        .find(|v| Some(*v) == asked)
        .unwrap_or(PROTOCOL_VERSIONS[0])
}

impl Server {
    pub fn new(state_dir: &Path, clock: impl FnMut() -> Now + 'static) -> Server {
        Server {
            state_dir: state_dir.to_path_buf(),
            clock: Box::new(clock),
            version: PROTOCOL_VERSIONS[0],
            max_chars: tools::MAX_TEXT_CHARS,
            check_wait: tools::CHECK_WAIT,
        }
    }

    /// A smaller bound on an answer, so a test can reach it with a few rows.
    #[cfg(test)]
    fn with_max_chars(mut self, max_chars: usize) -> Server {
        self.max_chars = max_chars;
        self
    }

    /// A shorter wait for `run_speed_check`, so a test's agent can answer
    /// or not within it.
    #[cfg(test)]
    fn with_check_wait(mut self, wait: std::time::Duration) -> Server {
        self.check_wait = wait;
        self
    }

    /// Answer every line until the input ends. An error is the output
    /// failing, which ends the conversation.
    pub fn serve(&mut self, input: &mut impl BufRead, output: &mut impl Write) -> io::Result<()> {
        loop {
            match read_line(input, MAX_LINE_BYTES)? {
                Line::Eof => return Ok(()),
                Line::TooLong => send(
                    output,
                    &fail(
                        Value::Null,
                        PARSE_ERROR,
                        "Parse error: the line is longer than this server reads.",
                    ),
                )?,
                Line::Text(bytes) => {
                    if let Some(answer) = self.handle_line(&bytes) {
                        send(output, &answer)?;
                    }
                }
            }
        }
    }

    /// One line in, at most one line out: nothing for a notification, for
    /// an answer from the client, or for a blank line.
    pub fn handle_line(&mut self, line: &[u8]) -> Option<Value> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        match serde_json::from_slice::<Value>(line) {
            Err(_) => Some(fail(
                Value::Null,
                PARSE_ERROR,
                "Parse error: the line is not JSON.",
            )),
            // A batch, which the 2025-03-26 revision allowed: its answers
            // together, notifications answered by nothing.
            Ok(Value::Array(items)) if items.is_empty() => Some(fail(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: an empty batch.",
            )),
            Ok(Value::Array(items)) => {
                let answers: Vec<Value> = items
                    .into_iter()
                    .filter_map(|m| self.handle_message(m))
                    .collect();
                (!answers.is_empty()).then_some(Value::Array(answers))
            }
            Ok(message) => self.handle_message(message),
        }
    }

    fn handle_message(&mut self, message: Value) -> Option<Value> {
        let Value::Object(object) = message else {
            return Some(fail(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: not a JSON-RPC object.",
            ));
        };
        // An answer to a request this server never sends: nothing to say.
        if !object.contains_key("method")
            && (object.contains_key("result") || object.contains_key("error"))
        {
            return None;
        }
        let id = match object.get("id") {
            None => None,
            Some(id @ (Value::String(_) | Value::Number(_))) => Some(id.clone()),
            Some(_) => {
                return Some(fail(
                    Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request: an id must be a string or a number.",
                ));
            }
        };
        let invalid = |why: &str| {
            Some(fail(
                id.clone().unwrap_or(Value::Null),
                INVALID_REQUEST,
                &format!("Invalid Request: {why}"),
            ))
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return invalid("jsonrpc must be \"2.0\".");
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return invalid("method must be a string.");
        };
        let params = object.get("params");
        match id {
            // A notification is never answered, not even one this server
            // does not know (`notifications/cancelled`, a progress note).
            None => {
                if method == "notifications/initialized" {
                    log::debug!("mcp: the client is ready");
                }
                None
            }
            Some(id) => Some(self.request(id, method, params)),
        }
    }

    fn request(&mut self, id: Value, method: &str, params: Option<&Value>) -> Value {
        let params = match params {
            None | Some(Value::Null) => None,
            Some(Value::Object(p)) => Some(p),
            Some(_) => {
                return fail(
                    id,
                    INVALID_PARAMS,
                    "Invalid params: params must be an object.",
                );
            }
        };
        match method {
            "initialize" => self.initialize(id, params),
            "ping" => reply(id, json!({})),
            "tools/list" => reply(id, json!({ "tools": tools::list(self.version) })),
            "tools/call" => self.call(id, params),
            _ => fail(
                id,
                METHOD_NOT_FOUND,
                &format!("Method not found: {}", echo(method)),
            ),
        }
    }

    fn initialize(&mut self, id: Value, params: Option<&Map<String, Value>>) -> Value {
        let asked = params
            .and_then(|p| p.get("protocolVersion"))
            .and_then(Value::as_str);
        self.version = negotiate(asked);
        let client = params
            .and_then(|p| p.get("clientInfo"))
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("a client");
        log::info!(
            "mcp: {} asked for protocol {asked:?} and gets {}",
            echo(client),
            self.version
        );
        let mut info = json!({ "name": "hopsense", "version": AGENT_VERSION });
        if self.version >= "2025-06-18" {
            info["title"] = json!(crate::config::brand().name);
        }
        reply(
            id,
            json!({
                "protocolVersion": self.version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": info,
                "instructions": INSTRUCTIONS,
            }),
        )
    }

    fn call(&mut self, id: Value, params: Option<&Map<String, Value>>) -> Value {
        let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
            return fail(
                id,
                INVALID_PARAMS,
                "Invalid params: tools/call needs the tool's name.",
            );
        };
        let empty = Map::new();
        let args = match params.and_then(|p| p.get("arguments")) {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(a)) => a,
            Some(_) => {
                return fail(
                    id,
                    INVALID_PARAMS,
                    "Invalid params: arguments must be an object.",
                );
            }
        };
        let now = (self.clock)();
        let ctx = tools::Ctx {
            state_dir: &self.state_dir,
            now: now.t,
            tz_offset_s: now.tz_offset_s,
            max_chars: self.max_chars,
            check_wait: self.check_wait,
        };
        let started = std::time::Instant::now();
        let outcome = tools::call(name, args, &ctx);
        log::debug!(
            "mcp: {} in {} ms",
            echo(name),
            started.elapsed().as_millis()
        );
        match outcome {
            None => fail(
                id,
                INVALID_PARAMS,
                &format!(
                    "Unknown tool: {}. The tools are {}.",
                    echo(name),
                    tools::NAMES.join(", ")
                ),
            ),
            Some(Ok(text)) => reply(
                id,
                json!({ "content": [{ "type": "text", "text": text }], "isError": false }),
            ),
            // The tool's own failure is an answer the model can act on,
            // not a protocol error.
            Some(Err(why)) => reply(
                id,
                json!({ "content": [{ "type": "text", "text": why }], "isError": true }),
            ),
        }
    }
}
