use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

pub const EXIT_SUCCESS: i32 = 0;
pub const EXIT_FATAL: i32 = 1;
pub const EXIT_VALIDATION_OR_CONFLICT: i32 = 2;
pub const EXIT_CANCELLED: i32 = 130;

#[derive(Debug, Error)]
pub enum AttError {
    #[error("{message}")]
    Fatal {
        code: &'static str,
        message: String,
        details: Option<Value>,
    },

    #[error("{message}")]
    Validation {
        code: &'static str,
        message: String,
        details: Option<Value>,
    },

    #[error("operation cancelled")]
    Cancelled,
}

impl AttError {
    pub fn fatal(code: &'static str, message: impl Into<String>) -> Self {
        Self::Fatal {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn fatal_with_details(
        code: &'static str,
        message: impl Into<String>,
        details: Value,
    ) -> Self {
        Self::Fatal {
            code,
            message: message.into(),
            details: Some(details),
        }
    }

    pub fn validation(code: &'static str, message: impl Into<String>) -> Self {
        Self::Validation {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn validation_with_details(
        code: &'static str,
        message: impl Into<String>,
        details: Value,
    ) -> Self {
        Self::Validation {
            code,
            message: message.into(),
            details: Some(details),
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Fatal { .. } => EXIT_FATAL,
            Self::Validation { .. } => EXIT_VALIDATION_OR_CONFLICT,
            Self::Cancelled => EXIT_CANCELLED,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Fatal { code, .. } | Self::Validation { code, .. } => code,
            Self::Cancelled => "cancelled",
        }
    }

    pub fn details(&self) -> Option<&Value> {
        match self {
            Self::Fatal { details, .. } | Self::Validation { details, .. } => details.as_ref(),
            Self::Cancelled => None,
        }
    }
}

impl From<std::io::Error> for AttError {
    fn from(err: std::io::Error) -> Self {
        Self::fatal("io_error", err.to_string())
    }
}

impl From<rusqlite::Error> for AttError {
    fn from(err: rusqlite::Error) -> Self {
        Self::fatal("sqlite_error", err.to_string())
    }
}

impl From<serde_json::Error> for AttError {
    fn from(err: serde_json::Error) -> Self {
        Self::fatal("json_error", err.to_string())
    }
}

pub type AttResult<T> = Result<T, AttError>;

#[derive(Debug, Serialize)]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct JsonEnvelope {
    pub ok: bool,
    pub command: String,
    pub exit_code: i32,
    pub data: Value,
    pub warnings: Vec<String>,
    pub error: Option<ErrorPayload>,
}

impl JsonEnvelope {
    pub fn success(command: impl Into<String>, data: Value, warnings: Vec<String>) -> Self {
        Self {
            ok: true,
            command: command.into(),
            exit_code: EXIT_SUCCESS,
            data,
            warnings,
            error: None,
        }
    }

    pub fn failure(
        command: impl Into<String>,
        err: &AttError,
        data: Value,
        warnings: Vec<String>,
    ) -> Self {
        Self {
            ok: false,
            command: command.into(),
            exit_code: err.exit_code(),
            data,
            warnings,
            error: Some(ErrorPayload {
                code: err.error_code().to_string(),
                message: err.to_string(),
                details: err.details().cloned(),
            }),
        }
    }
}
