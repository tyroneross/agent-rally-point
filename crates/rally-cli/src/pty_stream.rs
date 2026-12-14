// SPDX-FileCopyrightText: 2026 Tyrone Ross, Jr
// SPDX-License-Identifier: Apache-2.0

//! Explicit, local terminal input for trusted controllers. No room state,
//! provider acknowledgement, name lookup or resend on an ambiguous write.
//!
//! A line typed here lands in the pane exactly like a keystroke, so the agent
//! reading that pane could take it for the user's own input. When the calling
//! process is an agent, every line is sent with a fixed Rally frame in front.
//! Only an operator typing at a terminal sends unframed lines.
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const USAGE: &str = "rally pty-stream SOCKET PANE_ID\nSubmit trusted UTF-8 lines to an exact local ptyd pane. Each sent reply confirms only the PTY write. Never pipe untrusted output into a shell.\nLines from an agent process are prefixed with [RALLY AGENT INPUT | ...] so the pane's reader cannot take them for the user's typing.";

pub fn run(args: &[String]) -> io::Result<()> {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let [socket, pane] = args else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE));
    };
    let conn = UnixStream::connect(socket)?;
    conn.set_read_timeout(Some(Duration::from_secs(5)))?;
    conn.set_write_timeout(Some(Duration::from_secs(5)))?;
    let frame = rally_cli::origin::terminal_frame(&rally_cli::origin::current());
    pump(
        conn,
        pane,
        frame.as_deref(),
        io::stdin().lock(),
        io::stdout().lock(),
    )
}

fn pump(
    mut conn: UnixStream,
    pane: &str,
    frame: Option<&str>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let request = json!({"id":"open","method":"pane.input_stream","params":{"pane_id":pane}});
    conn.write_all(format!("{request}\n").as_bytes())?;
    let mut reply = BufReader::new(conn);
    let mut line = String::new();
    reply.by_ref().take(8192).read_line(&mut line)?;
    let ack: Value = serde_json::from_str(&line)?;
    if !line.ends_with('\n')
        || ack["id"] != "open"
        || ack["result"]["type"] != "input_stream_v1"
        || ack["result"]["pane_id"] != pane
    {
        return Err(io::Error::other(
            "ptyd rejected stream or pane. No input sent",
        ));
    }
    output.write_all(b"stream\n")?;
    output.flush()?;
    loop {
        line.clear();
        if input.by_ref().take(65537).read_line(&mut line)? == 0 {
            return Ok(());
        }
        if !line
            .strip_suffix('\n')
            .is_some_and(|s| !s.is_empty() && !s.contains(char::is_control))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a complete 1–65535 byte line without control characters",
            ));
        }
        // The frame counts toward the pane's line limit, so a framed line
        // that no longer fits is refused instead of being sent unframed.
        let framed = format!("{}{line}", frame.unwrap_or(""));
        if framed.len() > 65536 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "line is too long once the agent input frame is added",
            ));
        }
        let mut response = [0; 5];
        if reply.get_mut().write_all(framed.as_bytes()).is_err()
            || reply.read_exact(&mut response).is_err()
            || &response != b"sent\n"
        {
            return Err(io::Error::other(
                "unknown write outcome. Inspect the pane before retrying",
            ));
        }
        output.write_all(&response)?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_case(input: &[u8], pane: &'static str, ack: bool) -> (bool, Vec<u8>, String) {
        run_framed(input, pane, ack, None)
    }

    fn run_framed(
        input: &[u8],
        pane: &'static str,
        ack: bool,
        frame: Option<&str>,
    ) -> (bool, Vec<u8>, String) {
        let (client, server) = UnixStream::pair().unwrap();
        let handler = std::thread::spawn(move || {
            let mut socket = BufReader::new(server);
            let mut header = String::new();
            socket.read_line(&mut header).unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&header).unwrap()["method"],
                "pane.input_stream"
            );
            writeln!(
                socket.get_mut(),
                "{}",
                json!({"id":"open","result":{"type":"input_stream_v1","pane_id":pane}})
            )
            .unwrap();
            let mut received = String::new();
            while socket.read_line(&mut received).unwrap() != 0 {
                if !ack {
                    break;
                }
                socket.get_mut().write_all(b"sent\n").unwrap();
            }
            received
        });
        let mut out = Vec::new();
        let ok = pump(client, "exact", frame, input, &mut out).is_ok();
        (ok, out, handler.join().unwrap())
    }
    #[test]
    fn ordered_input() {
        assert_eq!(
            run_case(b"one\ntwo\n", "exact", true),
            (true, b"stream\nsent\nsent\n".to_vec(), "one\ntwo\n".into())
        );
    }
    #[test]
    fn agent_lines_carry_the_frame_and_operator_lines_do_not() {
        let agent = rally_cli::origin::Origin::Agent("CLAUDECODE".into());
        let frame = rally_cli::origin::terminal_frame(&agent).unwrap();
        let (ok, out, received) =
            run_framed(b"run the tests\nship it\n", "exact", true, Some(&frame));
        assert!(ok);
        assert_eq!(out, b"stream\nsent\nsent\n");
        assert_eq!(received, format!("{frame}run the tests\n{frame}ship it\n"));
        assert!(frame.contains("not typed by the user") && !frame.contains(char::is_control));
        assert!(rally_cli::origin::terminal_frame(&rally_cli::origin::Origin::Operator).is_none());
        // A line that fits alone but not with its frame is refused, not sent bare.
        let long = [vec![b'x'; 65500], b"\n".to_vec()].concat();
        let (ok, _, received) = run_framed(&long, "exact", true, Some(&frame));
        assert!(!ok && received.is_empty());
    }
    #[test]
    fn fail_closed() {
        for input in [
            b"no terminator".as_slice(),
            b"\n",
            b"a\rb\n",
            b"\x1b[200~\n",
            &vec![b'x'; 65537],
        ] {
            let (ok, _, received) = run_case(input, "exact", true);
            assert!(!ok && received.is_empty());
        }
        assert_eq!(
            run_case(b"one\n", "wrong", true),
            (false, vec![], String::new())
        );
        assert_eq!(
            run_case(b"one\ntwo\n", "exact", false),
            (false, b"stream\n".to_vec(), "one\n".into())
        );
    }
}
