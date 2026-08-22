use serde::Serialize;
use std::io::{self, Write};

pub const SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Serialize)]
pub struct Envelope<T> {
    pub schema_version: u8,
    #[serde(flatten)]
    pub payload: T,
}

impl<T> Envelope<T> {
    pub fn new(payload: T) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            payload,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError {
    pub code: &'static str,
    pub message: String,
}

impl CommandError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub fn error_value(error: &CommandError) -> serde_json::Value {
    serde_json::json!({
        "error": {
            "code": error.code,
            "message": error.message,
        }
    })
}

pub fn print_json<T: Serialize>(value: &T) -> anyhow::Result<()> {
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    serde_json::to_writer_pretty(&mut stdout, value)?;
    writeln!(stdout)?;
    Ok(())
}

pub fn print_error(error: &CommandError, json: bool) {
    let stderr = io::stderr();
    let mut stderr = stderr.lock();
    if json {
        let _ = serde_json::to_writer_pretty(&mut stderr, &error_value(error));
        let _ = writeln!(stderr);
    } else {
        let _ = writeln!(stderr, "error: {}", error.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize)]
    struct SessionsPayload {
        sessions: Vec<String>,
    }

    #[test]
    fn envelope_flattens_named_payload_beside_schema_version() {
        let value = serde_json::to_value(Envelope::new(SessionsPayload {
            sessions: vec!["42".to_string()],
        }))
        .expect("serialize envelope");
        assert_eq!(
            value,
            serde_json::json!({"schema_version": 1, "sessions": ["42"]})
        );
    }

    #[test]
    fn json_error_has_stable_code_and_message() {
        let value = error_value(&CommandError::new("not_found", "session 42 is not running"));
        assert_eq!(
            value,
            serde_json::json!({
                "error": {"code": "not_found", "message": "session 42 is not running"}
            })
        );
    }
}
