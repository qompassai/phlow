//! P1 client admission decisions. These helpers confer no process or dispatch authority.
//!
//! Only the host may select the D-1430 scope after verifying the registered local
//! theodolite identity. A server-provided name must never select that scope.

use rmcp::model::Tool;

/// Origin of read classification, selected by the operator's verified registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadScope {
    /// Every tool requires explicit, noncontradictory read-only annotations.
    Annotations,
    /// D-1430's single reviewed local theodolite registration, never name matching.
    ReviewedTheodolite,
}

/// Restrictions a future dispatcher must enforce before exposing any result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadAdmission {
    /// Ordinary read tool; other argument and result policies still apply.
    Read,
    /// List code-action summaries only; never return edit or command payloads.
    CodeActionSummaries,
}

/// Why a discovered tool cannot be used in P1. The caller retains its bounded name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionRefusal {
    /// Name cannot be represented safely in the P1 model tool namespace.
    InvalidName,
    /// Session control is prohibited in P1, even with a read-only claim.
    SessionControl,
    /// An explicitly destructive annotation contradicts read admission.
    Destructive,
    /// Neither explicit read-only annotations nor D-1430 classify this tool.
    Unclassified,
}

/// Classify one discovered tool without trusting its description or name as identity.
///
/// Work is bounded by the 32-byte tool-name limit. Missing/false read-only hints
/// fail closed outside D-1430. This is one admission check, not full admission:
/// trust, configured allowlists, schemas, arguments and live identity must also pass.
pub fn classify_read(scope: ReadScope, tool: &Tool) -> Result<ReadAdmission, AdmissionRefusal> {
    let name = tool.name.as_ref();
    if !valid_name(name) {
        return Err(AdmissionRefusal::InvalidName);
    }
    if name == "session_restart" {
        return Err(AdmissionRefusal::SessionControl);
    }
    let annotations = tool.annotations.as_ref();
    if annotations.is_some_and(|hints| hints.destructive_hint == Some(true)) {
        return Err(AdmissionRefusal::Destructive);
    }
    let annotated = annotations.is_some_and(|hints| hints.read_only_hint == Some(true));
    let admitted = match scope {
        ReadScope::Annotations => annotated,
        ReadScope::ReviewedTheodolite => reviewed_read(name),
    };
    if !admitted {
        return Err(AdmissionRefusal::Unclassified);
    }
    if name == "code_actions" {
        Ok(ReadAdmission::CodeActionSummaries)
    } else {
        Ok(ReadAdmission::Read)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn reviewed_read(name: &str) -> bool {
    matches!(
        name,
        "session_status"
            | "diagnostics"
            | "hover"
            | "definition"
            | "declaration"
            | "type_definition"
            | "implementation"
            | "references"
            | "document_symbols"
            | "workspace_symbols"
            | "code_actions"
            | "rename_preview"
    )
}

#[cfg(test)]
mod tests {
    use super::{AdmissionRefusal, ReadAdmission, ReadScope, classify_read};
    use rmcp::model::{Tool, ToolAnnotations};

    fn tool(name: &str) -> Tool {
        Tool::new(
            name.to_owned(),
            "untrusted description",
            serde_json::Map::new(),
        )
    }

    #[test]
    fn reviewed_table_admits_exact_twelve_tools() {
        let names = [
            "session_status",
            "diagnostics",
            "hover",
            "definition",
            "declaration",
            "type_definition",
            "implementation",
            "references",
            "document_symbols",
            "workspace_symbols",
            "code_actions",
            "rename_preview",
        ];
        for name in names {
            assert!(classify_read(ReadScope::ReviewedTheodolite, &tool(name)).is_ok());
        }
    }

    #[test]
    fn explicit_read_hint_admits_other_registered_servers() {
        let mut discovered = tool("other_read");
        discovered.annotations = Some(ToolAnnotations::new().read_only(true));
        assert_eq!(
            classify_read(ReadScope::Annotations, &discovered),
            Ok(ReadAdmission::Read)
        );
    }

    #[test]
    fn code_actions_require_summary_projection() {
        assert_eq!(
            classify_read(ReadScope::ReviewedTheodolite, &tool("code_actions")),
            Ok(ReadAdmission::CodeActionSummaries)
        );
    }

    #[test]
    fn valid_name_boundaries_are_accepted_with_annotations() {
        for name in ["a".to_owned(), format!("A{}", "_".repeat(31))] {
            let mut discovered = tool(&name);
            discovered.annotations = Some(ToolAnnotations::new().read_only(true));
            assert!(classify_read(ReadScope::Annotations, &discovered).is_ok());
        }
    }

    #[test]
    fn restart_is_refused_even_when_annotated_read_only() {
        let mut discovered = tool("session_restart");
        discovered.annotations = Some(ToolAnnotations::new().read_only(true));
        for scope in [ReadScope::Annotations, ReadScope::ReviewedTheodolite] {
            assert_eq!(
                classify_read(scope, &discovered),
                Err(AdmissionRefusal::SessionControl)
            );
        }
    }

    #[test]
    fn names_and_descriptions_cannot_impersonate_reviewed_registration() {
        let mut discovered = tool("diagnostics");
        discovered.description = Some("theodolite read-only diagnostics".into());
        assert_eq!(
            classify_read(ReadScope::Annotations, &discovered),
            Err(AdmissionRefusal::Unclassified)
        );
        assert_eq!(
            classify_read(ReadScope::ReviewedTheodolite, &tool("new_tool")),
            Err(AdmissionRefusal::Unclassified)
        );
        let mut unknown = tool("new_tool");
        unknown.annotations = Some(ToolAnnotations::new().read_only(true));
        assert_eq!(
            classify_read(ReadScope::ReviewedTheodolite, &unknown),
            Err(AdmissionRefusal::Unclassified)
        );
    }

    #[test]
    fn missing_false_and_contradictory_hints_fail_closed() {
        let mut discovered = tool("other_read");
        for hints in [
            None,
            Some(ToolAnnotations::new()),
            Some(ToolAnnotations::new().read_only(false)),
        ] {
            discovered.annotations = hints;
            assert_eq!(
                classify_read(ReadScope::Annotations, &discovered),
                Err(AdmissionRefusal::Unclassified)
            );
        }
        discovered = tool("diagnostics");
        discovered.annotations = Some(ToolAnnotations::new().read_only(true).destructive(true));
        assert_eq!(
            classify_read(ReadScope::ReviewedTheodolite, &discovered),
            Err(AdmissionRefusal::Destructive)
        );
    }

    #[test]
    fn malformed_names_never_reach_admission() {
        for name in ["", "_a", "1a", "a-b", "a/b", "λ", &"a".repeat(33)] {
            let mut discovered = tool(name);
            discovered.annotations = Some(ToolAnnotations::new().read_only(true));
            assert_eq!(
                classify_read(ReadScope::Annotations, &discovered),
                Err(AdmissionRefusal::InvalidName)
            );
        }
    }
}
