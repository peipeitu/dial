//! Standalone std-only app-server fixture compiled by the desktop and Rust tests.
//! Only the synthetic mode name is recorded. Never echo inputs or load credentials.
use std::{
    env, fs,
    io::{self, BufRead, Write},
    path::PathBuf,
};

fn expect(input: &mut impl BufRead, method: &str) -> io::Result<()> {
    let mut line = String::new();
    input.read_line(&mut line)?;
    if !line.contains(&format!(r#""method":"{method}""#)) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn main() -> io::Result<()> {
    if env::args_os().skip(1).collect::<Vec<_>>() != ["app-server"] {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let home = PathBuf::from(env::var_os("CODEX_HOME").ok_or(io::ErrorKind::NotFound)?);
    let day = fs::read_to_string(home.join("day.txt")).unwrap_or_else(|_| "2026-11-08".into());
    let mode = fs::read_to_string(home.join("mode.txt"))?;
    let mode = mode.trim();
    let (daily, total) = match mode {
        "alpha" => (1234, 12345),
        "live" => (2468, 24690),
        "beta" => (4321, 43210),
        "offline" | "stall" | "malformed" | "init-error" | "init-stall" | "helper" => (0, 0),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    expect(&mut input, "initialize")?;
    match mode {
        "init-error" => {
            return writeln!(output, r#"{{"id":1,"error":{{"message":"private-init"}}}}"#)
        }
        "init-stall" => {
            fs::write(home.join("ready"), [])?;
            return input.read_line(&mut String::new()).map(|_| ());
        }
        #[cfg(unix)]
        "helper" => {
            // Leave a child holding the stdout pipe after app-server exits.
            let _helper = std::process::Command::new("sleep").arg("2").spawn()?;
            fs::write(home.join("inherited"), [])?;
            return Ok(());
        }
        _ => {}
    }
    write!(output, "{{\"id\":1,\"result\":{{}}}}\r\n")?;
    output.flush()?;
    expect(&mut input, "initialized")?;
    expect(&mut input, "account/usage/read")?;
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("calls.txt"))?;
    writeln!(log, "{mode}")?;
    drop(log);
    write!(output, "{{\"method\":\"notice\"}}\r\n")?;
    match mode {
        "offline" => writeln!(output, r#"{{"id":2,"error":{{"message":"private-error"}}}}"#),
        "stall" => {
            let marker = fs::File::create(home.join("blocked.lock"))?;
            marker.lock()?;
            input.read_line(&mut String::new()).map(|_| ())
        }
        "malformed" => writeln!(output, "private-malformed"),
        _ => write!(
            output,
            "{{\"id\":2,\"result\":{{\"summary\":{{\"lifetimeTokens\":{total}}},\"dailyUsageBuckets\":[{{\"startDate\":\"{day}\",\"tokens\":{daily}}}]}}}}\r\n"
        ),
    }
}
