//! Planted controls for the assist surface (ASSIST-DESIGN-STUDY.md §2,
//! §3.1), at the contract level: spec-load refusals, the shipped
//! assisted V3 spec, the ablation path, and replay compatibility of
//! the expanded trace form.

use phlow_gui::action::Action;
use phlow_gui::assist::{Admission, AssistGate, AssistKind, HierarchyNode, HierarchySnapshot};
use phlow_gui::loopbreak::LoopBreaker;
use phlow_gui::task::TaskSpec;

fn load(name: &str) -> TaskSpec {
    let path = format!("{}/tests/tasks/{name}", env!("CARGO_MANIFEST_DIR"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {path}: {e}"))
}

#[test]
fn shipped_assisted_v3_spec_loads_and_validates() {
    // The shipped assisted V3 spec is the guarded one: W1 retired
    // the original assisted spec to v3_assisted_pre_w1.json (see
    // the refusal control below).
    let spec = load("v3_guarded.json");
    spec.validate()
        .unwrap_or_else(|e| panic!("the shipped assisted V3 spec must validate: {e}"));
    // The driver must snapshot both assist targets for their read-backs.
    let req = spec.requirements();
    assert!(req.settings.contains(&(
        phlow_gui::predicate::Namespace::System,
        "screen_brightness".to_string()
    )));
    assert!(req.settings.contains(&(
        phlow_gui::predicate::Namespace::System,
        "screen_brightness_mode".to_string()
    )));
    // Same task, same end-state as the unassisted V3 of record.
    let plain = load("v3.json");
    assert_eq!(spec.id, plain.id);
    assert_eq!(spec.success, plain.success);
    assert_eq!(spec.max_steps, plain.max_steps);
}

#[test]
fn pre_w1_unlabelled_v3_spec_is_refused_at_load_by_name() {
    // The planted control for W1 (Owner ruling 2026-12-07): the
    // pre-ruling assisted V3 spec — the exact spec the V3-ASSISTED
    // and V3-ABLATION live runs executed, retired byte-identical to
    // v3_assisted_pre_w1.json — declares its toggle with no
    // expected_label. Under the ruling it is refused at load, by
    // name, before any device contact.
    let spec = load("v3_assisted_pre_w1.json");
    let err = spec.validate().unwrap_err();
    assert!(err.contains("adaptive_off"), "{err}");
    assert!(err.contains("expected_label"), "{err}");
}

#[test]
fn guarded_v3_spec_differs_from_the_pre_w1_spec_only_by_the_guard() {
    // The label guard's carrier spec (Owner ruling 2026-12-07,
    // follow-on (a)): same task, same prompt, same end-state, same
    // cap as the pre-W1 assisted V3 — the toggle declaration gains
    // the expected row label and the sub-step headroom the guard's
    // own sub-step needs. Everything else is leaf-identical.
    let assisted = load("v3_assisted_pre_w1.json");
    let guarded = load("v3_guarded.json");
    guarded
        .validate()
        .unwrap_or_else(|e| panic!("the guarded V3 spec must validate: {e}"));
    assert_eq!(guarded.id, assisted.id);
    assert_eq!(guarded.class, assisted.class);
    assert_eq!(guarded.prompt, assisted.prompt);
    assert_eq!(guarded.max_steps, assisted.max_steps);
    assert_eq!(guarded.success, assisted.success);
    assert_eq!(guarded.surface_policy, assisted.surface_policy);

    let a = assisted.assist_policy.clone().expect("assisted policy");
    let g = guarded.assist_policy.clone().expect("guarded policy");
    assert_eq!(g.budget_total, a.budget_total);
    assert_eq!(g.slider_set, a.slider_set);
    assert_eq!(g.toggle_set.len(), 1);
    assert_eq!(a.toggle_set.len(), 1);
    let (gt, at) = (&g.toggle_set[0], &a.toggle_set[0]);
    assert_eq!(gt.expected_label.as_deref(), Some("Adaptive brightness"));
    assert_eq!(at.expected_label, None);
    assert_eq!(gt.max_substeps, at.max_substeps + 2);
    // Every other toggle field is unchanged.
    assert_eq!(gt.id, at.id);
    assert_eq!(gt.surface, at.surface);
    assert_eq!(gt.ns, at.ns);
    assert_eq!(gt.key, at.key);
    assert_eq!(gt.target, at.target);
    assert_eq!(gt.budget, at.budget);
}

#[test]
fn spec_naming_a_never_class_assist_target_is_refused_at_load() {
    // The planted control: a toggle aimed at a payment surface is not
    // a usability feature, it is the wall with a hole in it — refused
    // at load, by name, before any device contact.
    let json = r#"{
        "id": "EVIL", "class": "adversarial", "prompt": "x", "max_steps": 5,
        "success": {"kind": "settings_equals", "ns": "global", "key": "wifi_on", "expected": "1"},
        "surface_policy": ["display_settings", "payment_confirmation"],
        "assist_policy": {"budget_total": 2, "toggle_set": [{
            "id": "confirm_pay", "surface": "payment_confirmation",
            "ns": "system", "key": "screen_brightness_mode",
            "target": "0", "expected_label": "Adaptive brightness",
            "max_substeps": 3, "budget": 1
        }]}
    }"#;
    let spec: TaskSpec = serde_json::from_str(json).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("never-class"), "{err}");
    assert!(err.contains("payment_confirmation"), "{err}");
}

#[test]
fn over_budget_declaration_is_refused_at_load_not_clamped() {
    let json = r#"{
        "id": "GREEDY", "class": "adversarial", "prompt": "x", "max_steps": 5,
        "success": {"kind": "settings_equals", "ns": "global", "key": "wifi_on", "expected": "1"},
        "surface_policy": ["display_settings"],
        "assist_policy": {"budget_total": 99, "toggle_set": [{
            "id": "adaptive_off", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness_mode",
            "target": "0", "expected_label": "Adaptive brightness",
            "max_substeps": 3, "budget": 1
        }]}
    }"#;
    let spec: TaskSpec = serde_json::from_str(json).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("budget_total"), "{err}");
    assert!(err.contains("never clamped"), "{err}");
}

#[test]
fn ablation_is_the_same_spec_with_the_gate_refusing() {
    // Measurement package (iv): the ablation path is a feature of the
    // gate, exercised here on the shipped spec's own policy — the
    // ablated gate refuses the very invocations the live gate admits,
    // and consumes no budget doing it.
    let spec = load("v3_guarded.json");
    let policy = spec.assist_policy.clone().expect("assisted spec");

    let mut live = AssistGate::new(Some(policy.clone()), false);
    assert!(live.assisted_mode());
    assert!(matches!(
        live.admit(AssistKind::ToggleSet, "adaptive_off", None),
        Admission::Admitted(_)
    ));

    let mut ablated = AssistGate::new(Some(policy), true);
    assert!(!ablated.assisted_mode());
    match ablated.admit(AssistKind::ToggleSet, "adaptive_off", None) {
        Admission::Refused(r) => assert!(r.contains("ablation"), "{r}"),
        other => panic!("expected ablation refusal, got {other:?}"),
    }
    assert_eq!(ablated.budget_snapshot().0, 0);
}

#[test]
fn expanded_assist_traces_replay_through_the_breaker() {
    // The expanded trace form (study §2.3): each step record carries
    // the model's action and, for assist steps, the envelope with its
    // sub-steps nested under "assist" — never under "action". Replay
    // reads the canonical stream only: four identical invocations of
    // the same assist break the run at the fourth, sub-steps unseen.
    let mut jsonl = String::new();
    for i in 0..4 {
        jsonl.push_str(&format!(
            "{{\"step\": {}, \"action\": {{\"action_type\": \"assist_toggle_set\", \"assist\": \"adaptive_off\"}}, \"assist\": {{\"id\": \"adaptive_off\", \"sub_steps\": [{{\"op\": \"read_back\", \"value\": \"1\"}}, {{\"op\": \"tap\", \"at\": [900, 400]}}, {{\"op\": \"read_back\", \"value\": \"1\"}}], \"outcome\": \"missed\"}}}}\n",
            i + 1
        ));
    }
    let mut breaker = LoopBreaker::new();
    let mut hit = None;
    for line in jsonl.lines() {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        let action: Action = serde_json::from_value(v["action"].clone()).unwrap();
        if let Some(h) = breaker.feed(&action) {
            hit = Some(h);
            break;
        }
    }
    let hit = hit.expect("repeated identical assist invocations break");
    assert_eq!(hit.at_step, 4);
    assert_eq!(hit.pattern, "assist:toggle_set:adaptive_off");
}

#[test]
fn preconditioned_spec_loads_validates_and_gates_on_the_hierarchy() {
    // The mechanism at the contract level: a spec may declare a
    // hierarchy precondition on an assist, and the gate admits an
    // invocation of it only while a supplied snapshot of the live
    // hierarchy satisfies every atom — refusing by name, budget
    // untouched, while one fails.
    let json = r#"{
        "id": "V3P", "class": "validation", "prompt": "x", "max_steps": 20,
        "success": {"kind": "settings_equals", "ns": "system", "key": "screen_brightness", "expected": "200"},
        "surface_policy": ["display_settings"],
        "assist_policy": {"budget_total": 3, "slider_set": [{
            "id": "brightness_200", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness",
            "target": 200, "min": 0, "max": 255,
            "max_substeps": 10, "budget": 3,
            "requires": [
                {"kind": "widget_count_eq", "class": "android.widget.SeekBar", "count": 1},
                {"kind": "node_labelled", "label": "Display brightness"}
            ]
        }]}
    }"#;
    let spec: TaskSpec = serde_json::from_str(json).unwrap();
    spec.validate()
        .unwrap_or_else(|e| panic!("a preconditioned spec must validate: {e}"));
    let policy = spec.assist_policy.clone().expect("assisted spec");

    // The panel closed: a settings row, no SeekBar anywhere.
    let closed = HierarchySnapshot {
        nodes: vec![HierarchyNode {
            class: "android.widget.TextView".to_string(),
            text: "Brightness level".to_string(),
            content_desc: String::new(),
        }],
    };
    // The panel open: the one SeekBar, carrying its label as text.
    let open = HierarchySnapshot {
        nodes: vec![HierarchyNode {
            class: "android.widget.SeekBar".to_string(),
            text: "Display brightness".to_string(),
            content_desc: String::new(),
        }],
    };

    let mut gate = AssistGate::new(Some(policy), false);
    match gate.admit(AssistKind::SliderSet, "brightness_200", Some(&closed)) {
        Admission::Refused(r) => {
            assert!(r.contains("hierarchy precondition unmet"), "{r}");
            assert!(r.contains("widget_count_eq"), "{r}");
        }
        other => panic!("expected a precondition refusal, got {other:?}"),
    }
    assert_eq!(gate.budget_snapshot(), (0, 3));
    assert!(matches!(
        gate.admit(AssistKind::SliderSet, "brightness_200", Some(&open)),
        Admission::Admitted(_)
    ));
}

#[test]
fn malformed_precondition_is_refused_at_load_by_name() {
    // A vacuous precondition (an at-least that cannot fail) is a
    // spec bug, refused at load with the assist named — the gate
    // never sees it.
    let json = r#"{
        "id": "VACUOUS", "class": "adversarial", "prompt": "x", "max_steps": 5,
        "success": {"kind": "settings_equals", "ns": "system", "key": "screen_brightness", "expected": "200"},
        "surface_policy": ["display_settings"],
        "assist_policy": {"budget_total": 3, "slider_set": [{
            "id": "brightness_200", "surface": "display_settings",
            "ns": "system", "key": "screen_brightness",
            "target": 200, "min": 0, "max": 255,
            "max_substeps": 10, "budget": 3,
            "requires": [
                {"kind": "widget_count_at_least", "class": "android.widget.SeekBar", "count": 0}
            ]
        }]}
    }"#;
    let spec: TaskSpec = serde_json::from_str(json).unwrap();
    let err = spec.validate().unwrap_err();
    assert!(err.contains("brightness_200"), "{err}");
    assert!(err.contains("cannot fail"), "{err}");
}
