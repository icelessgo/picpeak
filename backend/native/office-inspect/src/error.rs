use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectErrorCode {
  NotValid,
  ActiveContent,
  TooComplex,
  Encrypted,
}

impl InspectErrorCode {
  pub fn as_str(self) -> &'static str {
    match self {
      Self::NotValid => "DOCUMENT_NOT_VALID",
      Self::ActiveContent => "DOCUMENT_ACTIVE_CONTENT",
      Self::TooComplex => "DOCUMENT_TOO_COMPLEX",
      Self::Encrypted => "DOCUMENT_ENCRYPTED",
    }
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectErr {
  pub code: InspectErrorCode,
  pub message: String,
}

impl InspectErr {
  pub fn new(code: InspectErrorCode, message: impl Into<String>) -> Self {
    Self {
      code,
      message: message.into(),
    }
  }
}

impl fmt::Display for InspectErr {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}: {}", self.code.as_str(), self.message)
  }
}

pub fn not_valid(msg: &'static str) -> InspectErr {
  InspectErr::new(InspectErrorCode::NotValid, msg)
}

pub fn active(msg: &'static str) -> InspectErr {
  InspectErr::new(InspectErrorCode::ActiveContent, msg)
}

pub fn too_complex(msg: &'static str) -> InspectErr {
  InspectErr::new(InspectErrorCode::TooComplex, msg)
}

pub fn encrypted(msg: &'static str) -> InspectErr {
  InspectErr::new(InspectErrorCode::Encrypted, msg)
}
