use super::*;

// ---------- the catalogue: what a running resident offers, by name ----------
//
// At spawn the shim asks Claude for its catalogue (`list_models`, the request
// the launch wheel already sends on its own short start) and offers that in the
// model sheet. With no usable answer it keeps offering the four aliases. The
// answer is never traced and starts no turn. Older Claude builds answer an
// unknown request with an error or not at all, and must still take messages.

/// Claude 2.1.332's measured answer, the one the launch wheel's tests read.
const CATALOGUE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/claude-catalog-2.1.332.json"
));

/// A stand-in for Claude that reads stdin lines until it closes.
///
/// `get_context_usage` and `list_models` are answered together once both have
/// arrived, in the order `order` names (`poll-first` or `catalogue-first`), or
/// whichever has arrived when `seen?` is read, so a shim that never asks fails
/// at once instead of waiting.
/// `list_models` is answered per `catalogue`: `measured` (the fixture),
/// `error`, `unusable` (rows with no resolved model) or `silent`. A user
/// message is answered with an assistant record and a `result`, as a turn is.
/// The text `seen?` instead prints every line read so far, after those
/// answers, so a test can read back what the shim wrote without racing the
/// pipe.
fn a_fake_claude(order: &str, catalogue: &str) -> Child {
    std::process::Command::new("node")
        .arg("-e")
        .arg(
            r#"
            const [order, mode, measured] = process.argv.slice(1);
            const out = (v) => process.stdout.write((typeof v === 'string' ? v.trim() : JSON.stringify(v)) + '\n');
            const lines = require('node:readline').createInterface({ input: process.stdin });
            const seen = [];
            let poll = null, list = null, answered = false;
            const catalogueReply = (id) => {
                if (mode === 'measured') return measured;
                if (mode === 'error') return { type: 'control_response', response: { subtype: 'error', request_id: id, error: 'Unsupported control request subtype: list_models' } };
                if (mode === 'unusable') return { type: 'control_response', response: { subtype: 'success', request_id: id, response: { models: [{ value: 'opus', displayName: 'Opus' }] } } };
                return null;
            };
            const pollReply = (id) => ({ type: 'control_response', response: { subtype: 'success', request_id: id, response: {
                totalTokens: 1000, rawMaxTokens: 200000, percentage: 1, model: 'claude-opus-5-5' } } });
            const answer = () => {
                if (answered) return;
                answered = true;
                const replies = [poll === null ? null : pollReply(poll), list === null ? null : catalogueReply(list)];
                if (order === 'catalogue-first') replies.reverse();
                for (const reply of replies) if (reply !== null) out(reply);
            };
            lines.on('line', (line) => {
                seen.push(line);
                const r = JSON.parse(line);
                if (r.type === 'control_request') {
                    if (r.request.subtype === 'get_context_usage' && poll === null) poll = r.request_id;
                    if (r.request.subtype === 'list_models') list = r.request_id;
                    if (poll !== null && list !== null) answer();
                    return;
                }
                const text = r.message?.content?.[0]?.text;
                if (text === 'seen?') { answer(); out({ type: 'tunel-test', subtype: 'seen', lines: seen }); return; }
                out({ type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'echo: ' + text }] } });
                out({ type: 'result', subtype: 'success', is_error: false, result: 'echo: ' + text });
            });
            "#,
        )
        .args([order, catalogue, CATALOGUE])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node, for the fake Claude")
}

fn read_until(source: &mut Source, until: impl Fn(&ShimToCp) -> bool) -> Vec<ShimToCp> {
    let mut seen = Vec::new();
    loop {
        let msg = source
            .next_message()
            .unwrap_or_else(|| panic!("the harness closed before the awaited message: {seen:?}"));
        let done = until(&msg);
        seen.push(msg);
        if done {
            return seen;
        }
    }
}

fn is_test_record(msg: &ShimToCp, subtype: &str) -> bool {
    matches!(msg, ShimToCp::Trace { record, .. }
        if record["type"] == "tunel-test" && record["subtype"] == subtype)
}

/// The lines the fake read on stdin so far, asked for with a user message,
/// and every message the shim produced up to the answer.
fn lines_written(sink: &Sink, source: &mut Source) -> (Vec<serde_json::Value>, Vec<ShimToCp>) {
    sink.deliver(&CpToShim::UserMessage {
        text: "seen?".into(),
    })
    .expect("the fake reads its stdin");
    let seen = read_until(source, |m| is_test_record(m, "seen"));
    let Some(ShimToCp::Trace { record, .. }) = seen.last() else {
        unreachable!()
    };
    let lines = record["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|l| serde_json::from_str(l.as_str().expect("a line")).expect("a JSON line"))
        .collect();
    (lines, seen)
}

fn states(
    messages: &[ShimToCp],
) -> Vec<(
    Option<String>,
    Vec<String>,
    Vec<proto::payload::HarnessModelEntry>,
)> {
    messages
        .iter()
        .filter_map(|m| match m {
            ShimToCp::HarnessModelState {
                harness_model,
                available,
                entries,
                ..
            } => Some((harness_model.clone(), available.clone(), entries.clone())),
            _ => None,
        })
        .collect()
}

/// The catalogue as the shim must offer it: the launch wheel's own parse of
/// the measured answer.
fn measured_offer() -> (Vec<String>, Vec<proto::payload::HarnessModelEntry>) {
    let catalog = tunel_cp::launch_models::claude::parse_catalog(
        &serde_json::from_str(CATALOGUE).expect("the fixture is JSON"),
    )
    .expect("the fixture is a usable catalogue");
    let entries: Vec<_> = catalog
        .entries
        .into_iter()
        .map(|e| proto::payload::HarnessModelEntry {
            id: e.value,
            label: e.label,
            resolved: e.resolved,
        })
        .collect();
    (entries.iter().map(|e| e.id.clone()).collect(), entries)
}

fn fallback_offer() -> (Vec<String>, Vec<proto::payload::HarnessModelEntry>) {
    let ids: Vec<String> = ["opus", "sonnet", "haiku", "fable"]
        .map(String::from)
        .to_vec();
    let entries = ids
        .iter()
        .map(|id| proto::payload::HarnessModelEntry {
            id: id.clone(),
            label: id.clone(),
            resolved: None,
        })
        .collect();
    (ids, entries)
}

fn launch_args(mcp_enabled: bool) -> StartArgs {
    StartArgs {
        model_id: "tunel-abcd".into(),
        dir: std::path::PathBuf::from("/nonexistent"),
        harness_bin: "/nonexistent/claude".into(),
        mcp_enabled,
        claude_correlated_echo_acceptance_enabled: false,
        prompt: None,
        resume: None,
        allowed_tools: None,
        harness_model: None,
        provider: None,
        authority_generation: None,
        authority_revision: None,
    }
}

/// Mutation: drop the `list_models` write in `session_over_with_echo_gate`;
/// both cases then read no catalogue request.
#[test]
fn list_models_is_requested_at_spawn_with_or_without_mcp() {
    for mcp in [false, true] {
        let (sink, mut source) =
            session_over_for_launch(a_fake_claude("poll-first", "silent"), &launch_args(mcp));
        let (written, _) = lines_written(&sink, &mut source);
        let subtypes: Vec<&str> = written
            .iter()
            .filter(|l| l["type"] == "control_request")
            .map(|l| l["request"]["subtype"].as_str().unwrap_or(""))
            .collect();
        let list = written
            .iter()
            .find(|l| l["request"]["subtype"] == "list_models")
            .unwrap_or_else(|| panic!("no catalogue request with mcp={mcp}: {written:?}"));
        assert_eq!(list["request_id"], "tunel-list-models");
        assert_eq!(
            subtypes.first(),
            Some(&"get_context_usage"),
            "the context poll is still written first: {subtypes:?}"
        );
        assert_eq!(
            subtypes.contains(&"initialize"),
            mcp,
            "`initialize` is written only with MCP: {subtypes:?}"
        );
    }
}

/// Mutation: in `Source::classify`, return before queueing the state when the
/// catalogue arrives; neither order then offers the catalogue.
#[test]
fn the_catalogue_publishes_at_once_in_either_reply_order() {
    let (ids, entries) = measured_offer();
    let (fallback_ids, fallback_entries) = fallback_offer();
    let model = Some("claude-opus-5-5".to_string());

    let (sink, mut source) = session_over(a_fake_claude("poll-first", "measured"), "tunel-abcd");
    let (written, seen) = lines_written(&sink, &mut source);
    assert_eq!(
        states(&seen),
        vec![
            (model.clone(), fallback_ids, fallback_entries),
            (model.clone(), ids.clone(), entries.clone()),
        ],
        "{seen:?}"
    );
    assert_no_turn_and_no_trace_of_the_reply(&written, &seen);

    let (sink, mut source) =
        session_over(a_fake_claude("catalogue-first", "measured"), "tunel-abcd");
    let (written, seen) = lines_written(&sink, &mut source);
    assert_eq!(
        states(&seen),
        vec![(None, ids.clone(), entries.clone()), (model, ids, entries),],
        "{seen:?}"
    );
    assert_no_turn_and_no_trace_of_the_reply(&written, &seen);
}

fn assert_no_turn_and_no_trace_of_the_reply(written: &[serde_json::Value], seen: &[ShimToCp]) {
    // The only message the harness read is the test's own `seen?`.
    let messages: Vec<_> = written.iter().filter(|l| l["type"] == "user").collect();
    assert_eq!(
        messages.len(),
        1,
        "the catalogue started a turn: {written:?}"
    );
    for m in seen {
        if let ShimToCp::Trace { record, .. } = m {
            assert_ne!(
                record["response"]["request_id"], "tunel-list-models",
                "the catalogue reply reached the trace: {record}"
            );
            assert_ne!(record["type"], "result", "a turn ran: {record}");
        }
    }
}

/// Mutation: offer the first usable-looking rows of any successful reply
/// instead of `parse_catalog`'s answer; the unusable case then offers `Opus`.
#[test]
fn without_a_catalogue_the_four_names_are_offered() {
    let fallback = fallback_offer();
    for mode in ["error", "unusable", "silent"] {
        let (sink, mut source) = session_over(a_fake_claude("poll-first", mode), "tunel-abcd");
        let (written, seen) = lines_written(&sink, &mut source);
        assert_no_turn_and_no_trace_of_the_reply(&written, &seen);
        let offered = states(&seen);
        assert!(!offered.is_empty(), "{mode}: nothing was offered: {seen:?}");
        for (_, ids, entries) in offered {
            assert_eq!((ids, entries), fallback, "{mode}: {seen:?}");
        }
    }
}

/// Mutation: trace the catalogue reply instead of swallowing it; the error
/// case then reaches the trace and the assertion on it fails.
#[test]
fn an_older_claude_still_answers_chat_after_the_catalogue_request() {
    for mode in ["error", "unusable", "silent"] {
        let (sink, mut source) = session_over(a_fake_claude("poll-first", mode), "tunel-abcd");
        let (written, mut seen) = lines_written(&sink, &mut source);
        assert!(
            written
                .iter()
                .any(|l| l["request"]["subtype"] == "list_models"),
            "{mode}: the catalogue was never asked for: {written:?}"
        );
        sink.deliver(&CpToShim::UserMessage {
            text: "hello".into(),
        })
        .expect("the fake reads its stdin");
        seen.extend(read_until(
            &mut source,
            |m| matches!(m, ShimToCp::Trace { record, .. } if record["type"] == "result"),
        ));
        assert!(
            seen.iter()
                .any(|m| matches!(m, ShimToCp::Trace { record, .. }
                if record["type"] == "assistant"
                    && record["message"]["content"][0]["text"] == "echo: hello")),
            "{mode}: no assistant record: {seen:?}"
        );
        for m in &seen {
            if let ShimToCp::Trace { record, .. } = m {
                assert_ne!(
                    record["response"]["request_id"], "tunel-list-models",
                    "{mode}: the catalogue reply reached the trace: {record}"
                );
            }
        }
    }
}
