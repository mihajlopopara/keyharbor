//! Key commands: a change to one key, stated as intent rather than as store
//! syntax. Each store adapter translates a command into its own protocol, and
//! the edits of existing elements are compare-and-set: they apply only if the
//! element still holds what the user loaded.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::value::Arg;

/// One element of a key's value, as written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum Element {
    String {
        value: Arg,
    },
    HashField {
        field: Arg,
        value: Arg,
    },
    /// `head`: added at the head of the list instead of the tail (only for
    /// adding; ignored by a replace).
    ListItem {
        value: Arg,
        #[serde(default)]
        head: bool,
    },
    SetMember {
        member: Arg,
    },
    /// `score` is the decimal text the user typed (`inf`, `-inf` allowed).
    ZsetMember {
        member: Arg,
        score: String,
    },
    /// A new entry with a store-assigned id.
    StreamEntry {
        fields: Vec<(Arg, Arg)>,
    },
}

/// An existing element, with what it held when it was loaded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export)]
pub enum ElementRef {
    HashField { field: Arg, expected: Arg },
    ListItem { index: f64, expected: Arg },
    SetMember { member: Arg },
    ZsetMember { member: Arg },
    StreamEntry { id: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "op", rename_all = "snake_case")]
#[ts(export)]
pub enum KeyCommand {
    /// Creates a key that must not exist yet, holding `first`.
    Create {
        key: Arg,
        first: Element,
        ttl_s: Option<f64>,
    },
    Delete {
        key: Arg,
    },
    /// With `overwrite: false` an existing `to` is reported as `name_taken`.
    Rename {
        key: Arg,
        to: Arg,
        overwrite: bool,
    },
    Expire {
        key: Arg,
        ttl_s: f64,
    },
    Persist {
        key: Arg,
    },
    /// Replaces a string value that still equals `expected`; keeps the TTL.
    ReplaceString {
        key: Arg,
        expected: Arg,
        value: Arg,
    },
    AddElement {
        key: Arg,
        element: Element,
    },
    /// Replaces an element that still holds what was loaded. `old` and `new`
    /// must be of the same type.
    ReplaceElement {
        key: Arg,
        old: ElementRef,
        new: Element,
    },
    RemoveElement {
        key: Arg,
        element: ElementRef,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CommandOutcome {
    Applied,
    /// The value or element changed since it was loaded; nothing was written.
    Changed,
    /// The new name (key, field or member) already exists; nothing was written.
    NameTaken,
    /// `Create` found the key already there; nothing was written.
    KeyExists,
}

/// A key command for one connection and database, as the UI sends it.
#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct KeyApplyRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub command: KeyCommand,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct KeyCommandResult {
    pub outcome: CommandOutcome,
    pub duration_ms: f64,
}

impl KeyCommand {
    pub fn key(&self) -> &Arg {
        match self {
            KeyCommand::Create { key, .. }
            | KeyCommand::Delete { key }
            | KeyCommand::Rename { key, .. }
            | KeyCommand::Expire { key, .. }
            | KeyCommand::Persist { key }
            | KeyCommand::ReplaceString { key, .. }
            | KeyCommand::AddElement { key, .. }
            | KeyCommand::ReplaceElement { key, .. }
            | KeyCommand::RemoveElement { key, .. } => key,
        }
    }

    /// Rejects input no store could apply, before anything is sent.
    pub fn validate(&self) -> EngineResult<()> {
        let whole_seconds = |s: f64, what: &str| {
            if s.is_finite() && s >= 1.0 && s.fract() == 0.0 {
                Ok(())
            } else {
                Err(invalid(format!("{what} must be a whole number of seconds, at least 1")))
            }
        };
        match self {
            KeyCommand::Create { first, ttl_s, .. } => {
                if let Some(s) = ttl_s {
                    whole_seconds(*s, "TTL")?;
                }
                first.validate()
            }
            KeyCommand::Expire { ttl_s, .. } => whole_seconds(*ttl_s, "TTL"),
            KeyCommand::AddElement { element, .. } => {
                if matches!(element, Element::String { .. }) {
                    return Err(invalid("a string has no elements to add".into()));
                }
                element.validate()
            }
            KeyCommand::ReplaceElement { old, new, .. } => {
                if !old.same_type(new) {
                    return Err(invalid(
                        "the new element must be of the same type as the old one".into(),
                    ));
                }
                old.validate()?;
                new.validate()
            }
            KeyCommand::RemoveElement { element, .. } => element.validate(),
            KeyCommand::Delete { .. }
            | KeyCommand::Rename { .. }
            | KeyCommand::Persist { .. }
            | KeyCommand::ReplaceString { .. } => Ok(()),
        }
    }
}

impl Element {
    fn validate(&self) -> EngineResult<()> {
        match self {
            Element::ZsetMember { score, .. } => {
                let s = score.trim();
                let ok = matches!(s, "inf" | "+inf" | "-inf") || s.parse::<f64>().is_ok_and(|v| !v.is_nan());
                if ok {
                    Ok(())
                } else {
                    Err(invalid(format!("score '{score}' is not a number")))
                }
            }
            Element::StreamEntry { fields } if fields.is_empty() => {
                Err(invalid("a stream entry needs at least one field".into()))
            }
            _ => Ok(()),
        }
    }
}

impl ElementRef {
    fn same_type(&self, e: &Element) -> bool {
        matches!(
            (self, e),
            (ElementRef::HashField { .. }, Element::HashField { .. })
                | (ElementRef::ListItem { .. }, Element::ListItem { .. })
                | (ElementRef::SetMember { .. }, Element::SetMember { .. })
                | (ElementRef::ZsetMember { .. }, Element::ZsetMember { .. })
        )
    }

    fn validate(&self) -> EngineResult<()> {
        match self {
            ElementRef::ListItem { index, .. } if !(index.is_finite() && index.fract() == 0.0) => {
                Err(invalid(format!("list index {index} is not a whole number")))
            }
            ElementRef::StreamEntry { id } if id.trim().is_empty() => Err(invalid("stream entry id is empty".into())),
            _ => Ok(()),
        }
    }
}

fn invalid(message: String) -> EngineError {
    EngineError::new(ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Arg {
        Arg::Text { text: s.into() }
    }

    #[test]
    fn json_shape_is_tagged_by_op_and_type() {
        let c = KeyCommand::ReplaceElement {
            key: t("h"),
            old: ElementRef::HashField {
                field: t("a"),
                expected: t("1"),
            },
            new: Element::HashField {
                field: t("b"),
                value: t("2"),
            },
        };
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["op"], "replace_element");
        assert_eq!(v["old"]["type"], "hash_field");
        let back: KeyCommand = serde_json::from_value(v).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn validation_rejects_impossible_input() {
        let bad = [
            KeyCommand::Expire {
                key: t("k"),
                ttl_s: 0.0,
            },
            KeyCommand::Expire {
                key: t("k"),
                ttl_s: 1.5,
            },
            KeyCommand::AddElement {
                key: t("k"),
                element: Element::ZsetMember {
                    member: t("m"),
                    score: "abc".into(),
                },
            },
            KeyCommand::AddElement {
                key: t("k"),
                element: Element::String { value: t("v") },
            },
            KeyCommand::AddElement {
                key: t("k"),
                element: Element::StreamEntry { fields: vec![] },
            },
            KeyCommand::ReplaceElement {
                key: t("k"),
                old: ElementRef::SetMember { member: t("a") },
                new: Element::ListItem {
                    value: t("b"),
                    head: false,
                },
            },
            KeyCommand::RemoveElement {
                key: t("k"),
                element: ElementRef::ListItem {
                    index: 0.5,
                    expected: t("x"),
                },
            },
        ];
        for c in bad {
            assert_eq!(c.validate().unwrap_err().kind, ErrorKind::InvalidInput, "{c:?}");
        }
        let good = KeyCommand::AddElement {
            key: t("z"),
            element: Element::ZsetMember {
                member: t("m"),
                score: "-inf".into(),
            },
        };
        assert!(good.validate().is_ok());
        assert_eq!(good.key(), &t("z"));
    }
}
