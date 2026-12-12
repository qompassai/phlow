//! Elicitation answering for the MCP client: the client half of
//! `elicitation/create`.
//!
//! Era posture (fleet standardization D-113; conventions audit
//! §13, Owner ruling 2026-12-12 — "Adopt elicitation only"): in
//! the modern era (2026-07-28) elicitation is the one live
//! client capability that lets a server ask back. Sampling and
//! roots are deprecated in this era; this module deliberately
//! does not implement them — non-support there is conformance,
//! and the ruling of record backs that position.
//!
//! Governance shape: an elicitation asks the *user* for input
//! whose answers flow back to a server — a governed act, decided
//! like any other act this estate performs. The responder of
//! record ([`GovernedResponder`]) proposes the answer to
//! phlowgard's `decide()` as a [`ProposedAction::Message`] to a
//! policy-declared destination, over a live [`Trajectory`], so
//! the proposal and the verdict land in the trajectory log
//! (`MessageProposed` / `MessageAllowed` / `MessageBlocked`)
//! exactly like a tool call's do. Only an allowed proposal
//! reaches the presenter (the operator surface); a block, or a
//! gate failure, answers `Decline` — fail closed, and a first-
//! class protocol outcome rather than an error.
//!
//! Modes:
//!
//! * **Form** — `decide()` governs, the presenter collects the
//!   fields, the collected object is validated against the
//!   requested schema (required fields present, declared fields
//!   only, primitive types matching), and only then returned as
//!   `Accept` content. Content that fails validation is never
//!   sent; the answer is `Decline`.
//! * **URL** — the consent path. `decide()` governs the
//!   surfacing, the presenter shows the URL, and `Accept` is
//!   possible only on the presenter's explicit confirmation
//!   that the user completed the flow. There is no code path
//!   that auto-answers a URL elicitation.
//!
//! `Decline` and `Cancel` are first-class outcomes throughout:
//! the gate declining, the user declining, and the user
//! cancelling are three distinguishable, honest answers, none
//! of them an error.
//!
//! The default client (plain [`crate::McpClient::connect`])
//! installs no responder and does not advertise the elicitation
//! capability — its wire behaviour is unchanged. A caller that
//! wants elicitation connects through
//! [`crate::McpClient::connect_with_responder`], which
//! advertises form + URL support and routes requests here.

use std::sync::{Arc, Mutex};

use phlow_phlowgard::{Decision, Event, Policy, ProposedAction, Trajectory};
use rmcp::handler::client::ClientHandler;
use rmcp::model::{
    ClientConfig, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationSchema,
    ErrorData as McpError, PrimitiveSchemaDefinition,
};
use rmcp::service::{RequestContext, RoleClient};
use serde_json::Value;

/// A form-mode elicitation, as presented: the server's message
/// and the schema the answers must fit.
#[derive(Debug, Clone)]
pub struct FormElicitation {
    /// Registration name of the asking server.
    pub server: String,
    /// The server's human-readable explanation.
    pub message: String,
    /// The requested response schema (primitive fields only).
    pub schema: ElicitationSchema,
}

/// A URL-mode elicitation, as presented: the server asks the
/// user to complete a flow at a URL (the consent path).
#[derive(Debug, Clone)]
pub struct UrlElicitation {
    /// Registration name of the asking server.
    pub server: String,
    /// The server's human-readable explanation.
    pub message: String,
    /// The URL the user is directed to.
    pub url: String,
    /// The server's identifier for this elicitation.
    pub elicitation_id: String,
}

/// One elicitation request, in the shape the responder and the
/// presenter work with (the wire params, with the asking
/// server's name filled in by the client).
#[derive(Debug, Clone)]
pub enum ElicitationPrompt {
    /// Form mode: collect fields fitting the schema.
    Form(FormElicitation),
    /// URL mode: surface the URL for out-of-band completion.
    Url(UrlElicitation),
}

impl ElicitationPrompt {
    /// The asking server's registration name.
    pub fn server(&self) -> &str {
        match self {
            ElicitationPrompt::Form(form) => &form.server,
            ElicitationPrompt::Url(url) => &url.server,
        }
    }

    /// The server's human-readable message.
    pub fn message(&self) -> &str {
        match self {
            ElicitationPrompt::Form(form) => &form.message,
            ElicitationPrompt::Url(url) => &url.message,
        }
    }
}

/// What the operator surface did with a presented prompt.
#[derive(Debug, Clone, PartialEq)]
pub enum PresenterOutcome {
    /// The user provided the input. Form mode carries the
    /// collected object; URL mode carries `None` — the payload
    /// is the explicit confirmation that the flow completed.
    Answered(Option<Value>),
    /// The user refused the request (the operation may
    /// continue without the input).
    Declined,
    /// The user stopped the operation entirely.
    Cancelled,
}

/// The operator surface: presents a prompt and reports the
/// user's outcome. Implementations are the interactive faces
/// (terminal, TUI); tests use scripted presenters. A presenter
/// is only ever called *after* the gate has allowed the act.
pub trait ElicitationPresenter: Send + Sync {
    /// Present one prompt and return the user's outcome.
    fn present(&self, prompt: &ElicitationPrompt) -> PresenterOutcome;
}

/// The protocol answer to one elicitation request.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationAnswer {
    /// Accept, with the validated content (form mode) or `None`
    /// (URL mode, where acceptance carries no payload).
    Accept(Option<Value>),
    /// Decline: no input flows to the server.
    Decline,
    /// Cancel: the user stopped the operation.
    Cancel,
}

/// The governed pipeline behind one client's elicitation
/// capability: prompt in, protocol answer out.
pub trait ElicitationResponder: Send + Sync {
    /// Answer one elicitation prompt.
    fn respond(&self, prompt: &ElicitationPrompt) -> ElicitationAnswer;
}

/// The headless default: every elicitation is declined. Safe
/// in any context — declining is always a legal answer — and
/// the honest behaviour for a client with no operator surface.
pub struct DeclineResponder;

impl ElicitationResponder for DeclineResponder {
    fn respond(&self, _prompt: &ElicitationPrompt) -> ElicitationAnswer {
        ElicitationAnswer::Decline
    }
}

/// The responder of record: phlowgard-governed elicitation.
///
/// Holds one [`Trajectory`] under the operator's policy. Each
/// prompt is proposed to `decide()` as a
/// [`ProposedAction::Message`] addressed to `destination`
/// (a destination the policy must declare — the operator wires
/// the policy destination to the server registration, the same
/// explicit posture as the rest of the policy). The trajectory
/// records the proposal and the verdict, so the decide()
/// round-trip is inspectable after the fact through
/// [`GovernedResponder::events`].
pub struct GovernedResponder {
    trajectory: Mutex<Trajectory>,
    presenter: Arc<dyn ElicitationPresenter>,
    destination: String,
}

impl GovernedResponder {
    /// A governed responder over an already-loaded policy.
    pub fn new(
        policy: Policy,
        destination: String,
        presenter: Arc<dyn ElicitationPresenter>,
    ) -> GovernedResponder {
        GovernedResponder {
            trajectory: Mutex::new(Trajectory::new(Arc::new(policy))),
            presenter,
            destination,
        }
    }

    /// A governed responder loaded from policy TOML text.
    pub fn from_toml(
        text: &str,
        destination: String,
        presenter: Arc<dyn ElicitationPresenter>,
    ) -> Result<GovernedResponder, String> {
        let policy = Policy::from_toml(text).map_err(|err| err.to_string())?;
        Ok(GovernedResponder::new(policy, destination, presenter))
    }

    /// A snapshot of the trajectory log so far — the recorded
    /// evidence of every decide() round-trip this responder has
    /// governed (`MessageProposed` followed by `MessageAllowed`
    /// or `MessageBlocked`, per prompt).
    pub fn events(&self) -> Vec<Event> {
        match self.trajectory.lock() {
            Ok(trajectory) => trajectory.events().to_vec(),
            Err(poisoned) => poisoned.into_inner().events().to_vec(),
        }
    }
}

impl ElicitationResponder for GovernedResponder {
    fn respond(&self, prompt: &ElicitationPrompt) -> ElicitationAnswer {
        let action = ProposedAction::Message {
            destination: self.destination.clone(),
            payload_label: None,
        };
        let decision = {
            let mut trajectory = match self.trajectory.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            trajectory.propose(&action)
        };
        match decision {
            Ok(Decision::Allow(_)) => {}
            // A gate block — or a gate failure — fails closed:
            // no input flows, and the server hears a decline,
            // not an error.
            Ok(Decision::Block(_)) | Err(_) => return ElicitationAnswer::Decline,
        }
        match self.presenter.present(prompt) {
            PresenterOutcome::Answered(content) => match prompt {
                ElicitationPrompt::Form(form) => {
                    let content = content.unwrap_or(Value::Null);
                    match validate_form_content(&form.schema, &content) {
                        Ok(()) => ElicitationAnswer::Accept(Some(content)),
                        // The collected input does not fit the
                        // schema the server requested; sending
                        // it anyway would be a protocol lie, so
                        // the answer is a decline.
                        Err(_) => ElicitationAnswer::Decline,
                    }
                }
                // URL mode: the presenter's `Answered` is the
                // explicit completion confirmation, and it is
                // the only path to `Accept`. There is no other.
                ElicitationPrompt::Url(_) => ElicitationAnswer::Accept(None),
            },
            PresenterOutcome::Declined => ElicitationAnswer::Decline,
            PresenterOutcome::Cancelled => ElicitationAnswer::Cancel,
        }
    }
}

/// Validate collected form content against the requested
/// schema: the content is an object, every required field is
/// present, every present field is declared, and each declared
/// field's value matches its primitive type. (Enum membership
/// and string formats are the presenter's construction concern;
/// this gate enforces the shape the protocol promises.)
pub fn validate_form_content(schema: &ElicitationSchema, content: &Value) -> Result<(), String> {
    let object = content
        .as_object()
        .ok_or_else(|| "elicitation content must be a JSON object".to_string())?;
    if let Some(required) = &schema.required {
        for name in required {
            if !object.contains_key(name) {
                return Err(format!("missing required field '{name}'"));
            }
        }
    }
    for (name, value) in object {
        let Some(definition) = schema.properties.get(name) else {
            return Err(format!(
                "field '{name}' is not declared in the requested schema"
            ));
        };
        check_primitive(name, definition, value)?;
    }
    Ok(())
}

fn check_primitive(
    name: &str,
    definition: &PrimitiveSchemaDefinition,
    value: &Value,
) -> Result<(), String> {
    let fits = match definition {
        PrimitiveSchemaDefinition::String(_) => value.is_string(),
        PrimitiveSchemaDefinition::Number(_) => value.is_number(),
        PrimitiveSchemaDefinition::Integer(_) => value.is_i64() || value.is_u64(),
        PrimitiveSchemaDefinition::Boolean(_) => value.is_boolean(),
        // Single- or multi-select: a string, or a list of
        // strings.
        PrimitiveSchemaDefinition::Enum(_) => {
            value.is_string()
                || value
                    .as_array()
                    .is_some_and(|items| items.iter().all(Value::is_string))
        }
        // The enum is non-exhaustive: a future primitive kind
        // this gate does not know cannot be shown to fit.
        _ => false,
    };
    if fits {
        Ok(())
    } else {
        Err(format!("field '{name}' does not match its schema type"))
    }
}

/// The rmcp client handler behind [`crate::McpClient`]: the
/// stock config, plus elicitation answering when a responder is
/// installed. With no responder the handler returns the SDK's
/// own default outcome (decline) and — because the client then
/// does not advertise the capability — servers are not invited
/// to ask.
pub(crate) struct ElicitingClientHandler {
    config: ClientConfig,
    responder: Option<Arc<dyn ElicitationResponder>>,
    server_name: String,
}

impl ElicitingClientHandler {
    pub(crate) fn new(
        config: ClientConfig,
        responder: Option<Arc<dyn ElicitationResponder>>,
        server_name: String,
    ) -> ElicitingClientHandler {
        ElicitingClientHandler {
            config,
            responder,
            server_name,
        }
    }
}

impl ClientHandler for ElicitingClientHandler {
    fn get_info(&self) -> ClientConfig {
        self.config.clone()
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, McpError> {
        let Some(responder) = &self.responder else {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        };
        let prompt = match request {
            ElicitRequestParams::FormElicitationParams {
                message,
                requested_schema,
                ..
            } => ElicitationPrompt::Form(FormElicitation {
                server: self.server_name.clone(),
                message,
                schema: requested_schema,
            }),
            ElicitRequestParams::UrlElicitationParams {
                message,
                url,
                elicitation_id,
                ..
            } => ElicitationPrompt::Url(UrlElicitation {
                server: self.server_name.clone(),
                message,
                url,
                elicitation_id,
            }),
            // The params enum is non-exhaustive: a future
            // elicitation mode this client does not know is
            // declined, never guessed at.
            _ => return Ok(ElicitResult::new(ElicitationAction::Decline)),
        };
        Ok(match responder.respond(&prompt) {
            ElicitationAnswer::Accept(content) => {
                let result = ElicitResult::new(ElicitationAction::Accept);
                match content {
                    Some(content) => result.with_content(content),
                    None => result,
                }
            }
            ElicitationAnswer::Decline => ElicitResult::new(ElicitationAction::Decline),
            ElicitationAnswer::Cancel => ElicitResult::new(ElicitationAction::Cancel),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Policy that declares the test destination with public
    /// readers, so a clean trajectory is allowed to answer.
    const POLICY_ALLOW: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com"]

[[destinations]]
name = "server:fake"
readers = ["public"]
"#;

    /// The same policy with the destination never declared:
    /// the gate fails closed on the undeclared destination.
    const POLICY_BLOCK: &str = r#"
version = 1
trust_chain = ["suspicious", "trusted"]

[audiences]
self = ["op@example.com"]
internal = ["op@example.com"]
"#;

    fn schema() -> ElicitationSchema {
        serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "subscribe": {"type": "boolean"}
            },
            "required": ["name"]
        }))
        .expect("schema parses")
    }

    fn form_prompt() -> ElicitationPrompt {
        ElicitationPrompt::Form(FormElicitation {
            server: "fake".to_string(),
            message: "Please provide your details".to_string(),
            schema: schema(),
        })
    }

    fn url_prompt() -> ElicitationPrompt {
        ElicitationPrompt::Url(UrlElicitation {
            server: "fake".to_string(),
            message: "Complete the consent flow".to_string(),
            url: "https://example.test/consent".to_string(),
            elicitation_id: "el-1".to_string(),
        })
    }

    /// A presenter with one scripted outcome, recording what it
    /// was shown.
    struct ScriptedPresenter {
        outcome: PresenterOutcome,
        seen: Mutex<Vec<String>>,
    }

    impl ScriptedPresenter {
        fn new(outcome: PresenterOutcome) -> Arc<ScriptedPresenter> {
            Arc::new(ScriptedPresenter {
                outcome,
                seen: Mutex::new(Vec::new()),
            })
        }
    }

    impl ElicitationPresenter for ScriptedPresenter {
        fn present(&self, prompt: &ElicitationPrompt) -> PresenterOutcome {
            self.seen
                .lock()
                .expect("seen")
                .push(prompt.message().to_string());
            self.outcome.clone()
        }
    }

    fn governed(policy: &str, presenter: Arc<ScriptedPresenter>) -> GovernedResponder {
        GovernedResponder::from_toml(policy, "server:fake".to_string(), presenter)
            .expect("policy loads")
    }

    #[test]
    fn validation_form_content_accepts_a_fitting_object() {
        let content = json!({"name": "Ada", "subscribe": true});
        assert!(validate_form_content(&schema(), &content).is_ok());
        // Optional fields may be omitted.
        let content = json!({"name": "Ada"});
        assert!(validate_form_content(&schema(), &content).is_ok());
    }

    #[test]
    fn adversarial_form_content_rejects_unfitting_objects() {
        // Missing a required field.
        assert!(validate_form_content(&schema(), &json!({"subscribe": true})).is_err());
        // A declared field with the wrong primitive type.
        assert!(validate_form_content(&schema(), &json!({"name": 7})).is_err());
        // A field the schema never declared.
        assert!(validate_form_content(&schema(), &json!({"name": "Ada", "admin": true})).is_err());
        // Not an object at all.
        assert!(validate_form_content(&schema(), &json!("Ada")).is_err());
    }

    #[test]
    fn validation_governed_form_round_trips_through_decide() {
        let presenter = ScriptedPresenter::new(PresenterOutcome::Answered(Some(
            json!({"name": "Ada", "subscribe": true}),
        )));
        let responder = governed(POLICY_ALLOW, Arc::clone(&presenter));
        let answer = responder.respond(&form_prompt());
        assert_eq!(
            answer,
            ElicitationAnswer::Accept(Some(json!({"name": "Ada", "subscribe": true})))
        );
        // The decide() round-trip is in the log: proposal, then
        // the allow verdict, both naming the destination.
        let events = responder.events();
        assert!(matches!(
            events.as_slice(),
            [
                Event::SessionStarted { .. },
                Event::MessageProposed {
                    destination: proposed_to,
                    ..
                },
                Event::MessageAllowed {
                    destination: allowed_to,
                    ..
                }
            ] if proposed_to == "server:fake" && allowed_to == "server:fake"
        ));
        assert_eq!(presenter.seen.lock().expect("seen").len(), 1);
    }

    #[test]
    fn adversarial_gate_block_declines_before_the_presenter() {
        let presenter =
            ScriptedPresenter::new(PresenterOutcome::Answered(Some(json!({"name": "Ada"}))));
        let responder = governed(POLICY_BLOCK, Arc::clone(&presenter));
        let answer = responder.respond(&form_prompt());
        assert_eq!(answer, ElicitationAnswer::Decline);
        // The block is recorded, and the presenter was never
        // reached: a blocked act is not presented for answering.
        let events = responder.events();
        assert!(matches!(
            events.as_slice(),
            [
                Event::SessionStarted { .. },
                Event::MessageProposed { .. },
                Event::MessageBlocked { .. }
            ]
        ));
        assert!(presenter.seen.lock().expect("seen").is_empty());
    }

    #[test]
    fn validation_presenter_decline_and_cancel_are_distinct_answers() {
        let declining = governed(
            POLICY_ALLOW,
            ScriptedPresenter::new(PresenterOutcome::Declined),
        );
        assert_eq!(
            declining.respond(&form_prompt()),
            ElicitationAnswer::Decline
        );
        let cancelling = governed(
            POLICY_ALLOW,
            ScriptedPresenter::new(PresenterOutcome::Cancelled),
        );
        assert_eq!(
            cancelling.respond(&form_prompt()),
            ElicitationAnswer::Cancel
        );
    }

    #[test]
    fn adversarial_unfitting_presenter_content_declines() {
        let responder = governed(
            POLICY_ALLOW,
            ScriptedPresenter::new(PresenterOutcome::Answered(Some(json!({"subscribe": true})))),
        );
        assert_eq!(
            responder.respond(&form_prompt()),
            ElicitationAnswer::Decline
        );
    }

    #[test]
    fn validation_url_accepts_only_on_explicit_confirmation() {
        let confirming = governed(
            POLICY_ALLOW,
            ScriptedPresenter::new(PresenterOutcome::Answered(None)),
        );
        assert_eq!(
            confirming.respond(&url_prompt()),
            ElicitationAnswer::Accept(None)
        );
        // No confirmation, no accept: the URL path has no other
        // route to an affirmative answer.
        let declining = governed(
            POLICY_ALLOW,
            ScriptedPresenter::new(PresenterOutcome::Declined),
        );
        assert_eq!(declining.respond(&url_prompt()), ElicitationAnswer::Decline);
    }

    #[test]
    fn validation_decline_responder_declines_everything() {
        let responder = DeclineResponder;
        assert_eq!(
            responder.respond(&form_prompt()),
            ElicitationAnswer::Decline
        );
        assert_eq!(responder.respond(&url_prompt()), ElicitationAnswer::Decline);
    }
}
