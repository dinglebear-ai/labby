//! UI schema types for the Bootstrap wizard and Settings rail.
//!
//! `UiSchema` is attached to `EnvVar` as a compile-time `&'static` reference.
//! The SDK owns only const-friendly metadata. Projection into JSON Schema or a
//! concrete frontend widget model belongs at the binary/UI boundary.

/// How a single environment-variable field should be rendered and validated.
#[derive(Debug, Clone, Copy, Default)]
pub struct UiSchema {
    /// Widget kind (text box, password field, URL bar, toggle, etc.).
    pub kind: FieldKind,
    /// Inline validation constraints applied before submit.
    pub validation: FieldValidation,
    /// True when the field should be hidden behind advanced settings by default.
    pub advanced: bool,
    /// Optional external help URL. Audit allows `https://`, plus localhost HTTP.
    pub help_url: Option<&'static str>,
    /// Optional single parent field dependency.
    pub depends_on: Option<&'static str>,
    /// Optional custom wizard hint. `None` means the standard wizard.
    pub wizard_kind: Option<WizardKind>,
    /// Optional action name used to fetch dynamic enum values.
    pub dynamic_source: Option<&'static str>,
}

/// Input widget variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldKind {
    /// Free-form single-line text.
    #[default]
    Text,
    /// Masked password / API key / token input.
    Secret,
    /// URL input with scheme validation.
    Url,
    /// Boolean toggle / checkbox.
    Bool,
    /// Numeric input.
    Number,
    /// File or directory path constrained by `FieldValidation::safe_root`.
    FilePath,
    /// Static enum values. Dynamic enums use `UiSchema::dynamic_source`.
    Enum {
        /// Static values accepted by this field.
        values: &'static [&'static str],
    },
}

/// Client-side validation rules applied before the wizard advances.
#[derive(Debug, Clone, Copy, Default)]
pub struct FieldValidation {
    /// Minimum string length (inclusive).
    pub min_length: Option<usize>,
    /// Maximum string length (inclusive).
    pub max_length: Option<usize>,
    /// ECMAScript-compatible regex the value must match.
    pub pattern: Option<&'static str>,
    /// Whether the field must be present and non-empty.
    pub required: bool,
    /// Safe root for `FieldKind::FilePath` validation.
    pub safe_root: Option<&'static str>,
}

/// Optional per-service wizard customisation hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardKind {
    /// Custom multi-step wizard identified by a static slug.
    Custom(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_schema_is_not_advanced() {
        assert!(!UiSchema::default().advanced);
    }
}
