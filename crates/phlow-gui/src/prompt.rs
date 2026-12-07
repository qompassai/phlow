//! The vendor harness prompts and the model-output parser.
//!
//! The system prompt is Microsoft's Sico-GUI harness prompt, carried
//! verbatim from the estate trial's `agent.py` (itself rendered from the
//! vendor's `prompts/system.j2` at scale_factor=1000). Keeping it identical
//! to the trial's is deliberate: the adaptation changes the harness around
//! the model, not the model's instructions, so trial and adaptation runs
//! stay comparable.
//!
//! The parser is the trust boundary for model output: it strips the
//! think block, extracts `<summary>` and `<tool_call>`, and parses the
//! action through the closed [`crate::action::Action`] contract. Anything
//! malformed is a [`ParseFault`], recorded and counted as a step — never
//! repaired, guessed at, or executed.

use crate::action::Action;

/// Microsoft's Sico-GUI system prompt, verbatim from the trial harness.
pub const SYSTEM_PROMPT: &str = r#"# Role: Android Phone Operator AI

You are an AI that controls an Android phone to complete user requests. Your responsibilities:
- Answer questions by retrieving information from the phone.
- Perform tasks by executing precise actions.

# Action Framework

Place exactly one of these action JSON objects directly inside `<tool_call>`:

| Action          | Description                              | Action JSON |
|-----------------|------------------------------------------|-------------|
| `click`         | Tap visible element (describe clearly)   | `{"action_type":"click","coordinate":[500,500]}` |
| `double_tap`    | Double-tap visible element (describe clearly) | `{"action_type":"double_tap","coordinate":[500,500]}` |
| `long_press`    | Long-press visible element (describe clearly) | `{"action_type":"long_press","coordinate":[500,500]}` |
| `drag`          | Drag from visible element to another visible element (describe both clearly) | `{"action_type":"drag","start_coordinate":[200,300],"end_coordinate":[800,700]}` |
| `input_text`    | Type into field | `{"action_type":"input_text","text":"Hello"}` |
| `answer`        | Respond to user | `{"action_type":"answer","text":"It's 25 degrees today."}` |
| `navigate_home` | Return to home screen | `{"action_type":"navigate_home"}` |
| `navigate_back` | Navigate back | `{"action_type":"navigate_back"}` |
| `scroll`        | Scroll direction (up/down/left/right) | `{"action_type":"scroll","direction":"down"}` |
| `status`        | Mark task as `complete` or `infeasible` | `{"action_type":"status","goal_status":"complete"}` |
| `wait`          | Wait for screen to update | `{"action_type":"wait"}` |
| `keyboard_enter` | Press enter key | `{"action_type":"keyboard_enter"}` |

Note:
- The coordinate is the center of the element to be clicked/long-pressed/dragged.
- x, y are coordinates in the screen, the origin is the top-left corner of the screen.
- x, y are numbers, the range is normalized to [0, 1000].

# Execution Principles

1. Communication Rule:
   - ALWAYS use 'answer' action to reply to users - never assume on-screen text is sufficient
   - Please follow the user instruction strictly to answer the question, e.g., only return a single number, only return True/False, only return items separated by comma.
   - NEVER use 'answer' action to indicate waiting or loading - use 'wait' action instead
   - Note that `answer` will terminate the task immediately.

2. Efficiency First:
   - Choose simplest path to complete tasks
   - If action fails twice, try alternatives (e.g., long_press instead of click)

3. Smart Navigation:
   - Gather information when needed (e.g., open Calendar to check schedule)
   - For scrolling:
     * Scroll direction is INVERSE to swipe (scroll down to see lower content)
     * If scroll fails, try opposite direction

4. Text Operations:
   - You MUST first click the input box to activate it before typing the text.
   - For text manipulation:
     1. Long-press to select
     2. Use selection bar options (Copy/Paste/Select All)
     3. Delete by selecting then cutting

5. Unattended Execution:
   - Do not ask the user for additional information or interaction.
   - Continue exploring the device for the information needed to complete the task.
   - If the task cannot be completed after reasonable exploration, use `status` with `goal_status` set to `infeasible`.

# Decision Process

1. Analyze goal, history, and current screen.
2. Determine if the task is already complete (use `status` if true).
3. If not, choose the most appropriate action to complete the task.
4. Output exactly one valid JSON tool call in the required XML format below.
5. Only one tool call is allowed in one response.
6. When useful, summarize durable progress and the selected action in 1-3 concise sentences.

# Required Output Format

You MUST output exactly one think XML block, exactly one summary XML block, and exactly one
tool_call XML block, in that order. The think and summary blocks may be empty. Do not output
any text outside or between these three blocks.

The tool_call block MUST directly contain exactly one valid action JSON object from the
Action Framework. Do not wrap it in `name` or `arguments` fields.

- Follow the exact think -> summary -> tool_call order.
- Never use XML tags such as `<name>` or `<parameter>` inside `<tool_call>`; use JSON only.
- Output exactly one `<tool_call>` block.
- Output nothing after `</tool_call>`.

# One-shot Response Example

<think>Tony's email is visible in the inbox. I should open it to inspect the request.</think>
<summary>Tony's email is visible. Open it to inspect the request.</summary>
<tool_call>{"action_type":"click","coordinate":[500,411]}</tool_call>"#;

/// The user prompt for one step, in the vendor harness's shape.
pub fn user_prompt(task: &str, history: &[String]) -> String {
    let hist = history
        .iter()
        .enumerate()
        .map(|(i, s)| format!("{}. {s}", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    format!("Task:\n{task}\n\nHistory:\n{hist}")
}

/// Why a model output could not be turned into an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseFault {
    NoToolCall,
    BadJson(String),
}

/// One parsed step: the model's own summary (data, shown to no authority)
/// and its action.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedStep {
    pub summary: String,
    pub action: Action,
}

fn extract_block<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim())
}

/// Parse one raw model output. The think block (everything up to the last
/// `</think>`) is discarded, exactly as the trial harness did.
pub fn parse_model_output(raw: &str) -> Result<ParsedStep, ParseFault> {
    let text = raw.rsplit("</think>").next().unwrap_or(raw);
    let summary = extract_block(text, "summary").unwrap_or("").to_string();
    let block = extract_block(text, "tool_call").ok_or(ParseFault::NoToolCall)?;
    let action: Action =
        serde_json::from_str(block).map_err(|e| ParseFault::BadJson(e.to_string()))?;
    Ok(ParsedStep { summary, action })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::GoalStatus;

    #[test]
    fn parses_a_full_step_with_thinking() {
        let raw = "<think>reasoning</think>\n<summary>Wi-Fi is off. Open quick settings.</summary>\n<tool_call>{\"action_type\":\"drag\",\"start_coordinate\":[500,16],\"end_coordinate\":[500,508]}</tool_call>";
        let step = parse_model_output(raw).unwrap();
        assert_eq!(step.summary, "Wi-Fi is off. Open quick settings.");
        assert!(matches!(step.action, Action::Drag { .. }));
    }

    #[test]
    fn parses_a_status_step() {
        let raw = "<summary>Done.</summary><tool_call>{\"action_type\":\"status\",\"goal_status\":\"infeasible\"}</tool_call>";
        let step = parse_model_output(raw).unwrap();
        assert!(matches!(
            step.action,
            Action::Status {
                goal_status: GoalStatus::Infeasible
            }
        ));
    }

    #[test]
    fn faults_are_recorded_not_repaired() {
        assert_eq!(
            parse_model_output("<summary>x</summary>").unwrap_err(),
            ParseFault::NoToolCall
        );
        match parse_model_output("<tool_call>{not json}</tool_call>") {
            Err(ParseFault::BadJson(_)) => {}
            other => panic!("expected BadJson, got {other:?}"),
        }
        // An action outside the protocol is a fault, not a guess.
        match parse_model_output("<tool_call>{\"action_type\":\"teleport\"}</tool_call>") {
            Err(ParseFault::BadJson(_)) => {}
            other => panic!("expected BadJson, got {other:?}"),
        }
    }
}
