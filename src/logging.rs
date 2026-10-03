use std::{
    error::Error as StdError,
    fmt::Display,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use serde_json::{Map, Number, Value};

use crate::auth::redact_string;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}
impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Clone, Debug)]
pub enum FieldValue {
    String(String),
    Error(String),
    Display(String),
    Json(Value),
}

#[derive(Clone, Debug)]
pub struct Field {
    pub key: String,
    pub value: FieldValue,
}
impl Field {
    pub fn string(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: FieldValue::String(value.into()),
        }
    }
    pub fn error(key: impl Into<String>, value: &(dyn StdError + 'static)) -> Self {
        Self {
            key: key.into(),
            value: FieldValue::Error(value.to_string()),
        }
    }
    pub fn display(key: impl Into<String>, value: impl Display) -> Self {
        Self {
            key: key.into(),
            value: FieldValue::Display(value.to_string()),
        }
    }
    pub fn json(key: impl Into<String>, value: Value) -> Self {
        Self {
            key: key.into(),
            value: FieldValue::Json(value),
        }
    }
    pub fn number(key: impl Into<String>, value: i64) -> Self {
        Self::json(key, Value::Number(Number::from(value)))
    }
    pub fn boolean(key: impl Into<String>, value: bool) -> Self {
        Self::json(key, Value::Bool(value))
    }
}

/// Cloneable logger with an owned, synchronized output sink for background workers.
#[derive(Clone)]
pub struct Logger {
    sink: Arc<Mutex<Box<dyn Write + Send>>>,
    threshold: Level,
}

impl Logger {
    pub fn new(sink: Box<dyn Write + Send>) -> Self {
        Self::with_level(sink, Level::Info)
    }
    pub fn with_level(sink: Box<dyn Write + Send>, threshold: Level) -> Self {
        Self {
            sink: Arc::new(Mutex::new(sink)),
            threshold,
        }
    }
    pub fn log(&self, level: Level, message: &str, fields: &[Field]) -> io::Result<()> {
        if level < self.threshold {
            return Ok(());
        }
        let mut record = Map::new();
        record.insert("level".into(), Value::String(level.as_str().into()));
        record.insert("msg".into(), Value::String(redact_string(message)));
        for field in fields {
            let value = match &field.value {
                FieldValue::String(text) | FieldValue::Error(text) | FieldValue::Display(text) => {
                    Value::String(redact_string(text))
                }
                FieldValue::Json(value) => redact_json(value),
            };
            record.insert(redact_string(&field.key), value);
        }
        let mut encoded = serde_json::to_vec(&Value::Object(record)).map_err(io::Error::other)?;
        encoded.push(b'\n');
        self.sink
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .write_all(&encoded)
    }
    pub fn debug(&self, message: &str, fields: &[Field]) -> io::Result<()> {
        self.log(Level::Debug, message, fields)
    }
    pub fn info(&self, message: &str, fields: &[Field]) -> io::Result<()> {
        self.log(Level::Info, message, fields)
    }
    pub fn warn(&self, message: &str, fields: &[Field]) -> io::Result<()> {
        self.log(Level::Warn, message, fields)
    }
    pub fn error(&self, message: &str, fields: &[Field]) -> io::Result<()> {
        self.log(Level::Error, message, fields)
    }
}

fn redact_json(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_string(text)),
        Value::Array(values) => Value::Array(values.iter().map(redact_json).collect()),
        Value::Object(fields) => {
            let mut redacted = Map::new();
            for (key, value) in fields {
                redacted.insert(redact_string(key), redact_json(value));
            }
            Value::Object(redacted)
        }
        scalar => scalar.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{error::Error, fmt, thread};

    #[derive(Clone)]
    struct SharedBuffer(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedBuffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    struct SecretDisplay(String);
    impl fmt::Display for SecretDisplay {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    #[derive(Debug)]
    struct SecretError(String);
    impl fmt::Display for SecretError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }
    impl Error for SecretError {}

    #[test]
    fn logger_owned_sink_survives_constructor_scope_and_clone() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let logger = { Logger::new(Box::new(SharedBuffer(bytes.clone()))) };
        let background = logger.clone();
        let thread = thread::spawn(move || background.info("worker", &[]).unwrap());
        thread.join().unwrap();
        assert!(
            String::from_utf8(bytes.lock().unwrap().clone())
                .unwrap()
                .contains("worker")
        );
    }

    #[test]
    fn typed_fields_are_redacted_and_scalar_types_survive() {
        let secret = "https://credential-user:super-secret@example.com/org/repo.git";
        let output = Arc::new(Mutex::new(Vec::new()));
        let logger = Logger::new(Box::new(SharedBuffer(output.clone())));
        logger
            .info(
                secret,
                &[
                    Field::string("string", secret),
                    Field::error("error", &SecretError(secret.into())),
                    Field::display("stringer", SecretDisplay(secret.into())),
                    Field::number("attempt", 2),
                    Field::boolean("ok", true),
                    Field::json("json_string", Value::String(secret.into())),
                    Field::json(
                        "nested_json",
                        serde_json::json!({"items": [secret, {"url": secret}], "count": 2}),
                    ),
                    Field::string(secret, "key is sensitive too"),
                ],
            )
            .unwrap();
        let bytes = output.lock().unwrap().clone();
        let raw = String::from_utf8(bytes.clone()).unwrap();
        assert!(!raw.contains("credential-user") && !raw.contains("super-secret"));
        assert!(!raw.contains("https://credential-user"));
        let record: Value = serde_json::from_slice(&bytes).unwrap();
        let expected = redact_string(secret);
        for key in ["msg", "string", "error", "stringer", "json_string"] {
            assert_eq!(record[key], expected);
        }
        assert_eq!(record["attempt"], 2);
        assert_eq!(record["ok"], true);
        assert_eq!(record["nested_json"]["count"], 2);
        assert_eq!(record["nested_json"]["items"][0], expected);
        assert_eq!(record["nested_json"]["items"][1]["url"], expected);
        assert_eq!(record[expected.as_str()], "key is sensitive too");
    }

    #[test]
    fn logger_filters_below_configured_level() {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let logger = Logger::with_level(Box::new(SharedBuffer(bytes.clone())), Level::Warn);
        logger.info("filtered", &[]).unwrap();
        logger.warn("written", &[]).unwrap();
        let output = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(!output.contains("filtered"));
        assert!(output.contains("written"));
    }
}
