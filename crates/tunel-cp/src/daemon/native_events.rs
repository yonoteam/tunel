//! Native children, as the harness itself announces them. The shim keys each
//! child from the harness's own stream; this side checks that the owner is
//! who it says, keeps the durable binding, projects the registry row, and
//! files each record in the child's conversation or, when no child could be
//! keyed, in the owner's unidentified channel. Never in the owner's own.

use super::Cp;
use crate::native::{NativeEventEnvelope, NativeEventKind, NativeKey, NativeLifecycleEvent};
use proto::payload::NativeState;

/// Child transcripts a pick-up will carry across at most.
const MAX_BACKFILL_CHILDREN: usize = 256;

impl Cp {
    pub(super) fn native_delegation_record(
        &self,
        owner: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let item = &record["item"];
        // Missing identity is not permission to preserve payload in a parent.
        let item_id = item["id"].as_str().unwrap_or_default();
        let thread_ids: Vec<String> = match item["type"].as_str() {
            Some("subAgentActivity") => item["agentThreadId"]
                .as_str()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            Some("collabAgentToolCall") => item["receiverThreadIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => return Ok(record),
        };
        let native_store = &self.native_store;
        let child_ids = self.registry.with(|registry| {
            let Some(parent) = registry.get(owner) else {
                return Ok(Vec::new());
            };
            if parent.harness != proto::harness::Harness::Codex {
                return Ok(Vec::new());
            }
            let Some(session) = parent.session_id.as_deref() else {
                return Ok(Vec::new());
            };
            if record["threadId"].as_str() != Some(session) {
                return Ok(Vec::new());
            }
            let Some(store) = native_store else {
                return Ok(Vec::new());
            };
            let store = store
                .lock()
                .map_err(|_| anyhow::anyhow!("native store poisoned"))?;
            Ok(thread_ids
                .iter()
                .filter_map(|thread| {
                    let key = crate::native::NativeKey {
                        execution_owner_id: owner.into(),
                        harness_session_id: session.into(),
                        native_agent_id: thread.clone(),
                    };
                    let bound = store.get(&key)?;
                    let child = registry.get(&bound.model_id)?;
                    (!bound.tombstoned
                        && child.parent_id.as_deref() == Some(owner)
                        && child.execution.native_generation == bound.generation)
                        .then_some(bound.model_id)
                })
                .collect())
        }).unwrap_or_else(|error| {
            tracing::warn!(owner, %error, "native delegation links unavailable; retaining sanitized lifecycle");
            Vec::new()
        });
        // An allowlist keeps future payload fields from silently reintroducing
        // hidden child transcript into the parent's lifecycle link.
        let mut lifecycle = serde_json::Map::new();
        for field in [
            "id",
            "type",
            "kind",
            "agentThreadId",
            "agentPath",
            "tool",
            "status",
            "senderThreadId",
            "receiverThreadIds",
            "model",
            "reasoningEffort",
        ] {
            if let Some(value) = item.get(field) {
                lifecycle.insert(field.into(), value.clone());
            }
        }
        if let Some(states) = item["agentsStates"].as_object() {
            lifecycle.insert(
                "agentsStates".into(),
                serde_json::Value::Object(
                    states
                        .iter()
                        .map(|(id, state)| {
                            (id.clone(), serde_json::json!({"status":state["status"]}))
                        })
                        .collect(),
                ),
            );
        }
        let lifecycle = serde_json::Value::Object(lifecycle);
        let mut metadata = serde_json::Map::new();
        for field in ["threadId", "turnId"] {
            if let Some(value) = record.get(field) {
                metadata.insert(field.into(), value.clone());
            }
        }
        metadata.insert("item".into(), lifecycle);
        let mut typed = serde_json::to_value(proto::payload::NativeDelegationTrace {
            item_id: item_id.into(),
            thread_ids,
            child_ids,
            raw: serde_json::Value::Object(metadata),
        })?;
        typed["type"] = serde_json::json!("tunel");
        typed["subtype"] = serde_json::json!("native_delegation");
        Ok(typed)
    }

    pub(super) fn reconcile_metadata_bindings(&self) -> anyhow::Result<()> {
        let Some(store) = &self.native_store else {
            return Ok(());
        };
        let mut pending: Vec<_> = store
            .lock()
            .map_err(|_| anyhow::anyhow!("native store poisoned"))?
            .records()
            .into_iter()
            .filter(|row| row.parent_thread_id.is_some() && !row.tombstoned)
            .collect();
        let persisted = self.registry.with(|registry| {
            Ok(registry.batch_native_startup_projection(|registry| {
                // Parent-first, independent of the order of hashed child keys.
                while !pending.is_empty() {
                    let before = pending.len();
                    let mut waiting = Vec::new();
                    for row in std::mem::take(&mut pending) {
                        let parent = row.parent_thread_id.as_deref().expect("filtered metadata");
                        let ready = parent == row.key.harness_session_id || {
                            let key = crate::native::NativeKey {
                                native_agent_id: parent.into(),
                                ..row.key.clone()
                            };
                            registry.get(&key.stable_id()).is_some()
                        };
                        if ready {
                            // A binding that no longer projects (its owner's
                            // session has since changed, say) is left undrawn
                            // and logged. It must never stop the daemon: a
                            // refused start takes the tunnel down with it.
                            if let Err(error) = Self::project_child_in_registry(registry, &row) {
                                tracing::warn!(model_id = %row.model_id, %error, "a native binding was not projected at startup");
                            }
                        } else {
                            waiting.push(row);
                        }
                    }
                    if waiting.len() == before {
                        tracing::warn!(
                            count = waiting.len(),
                            "native bindings with an orphan or cyclic parent were not projected"
                        );
                        break;
                    }
                    pending = waiting;
                }
            }))
        })?;
        if let Err(error) = persisted {
            tracing::warn!(%error, "native startup projection was not persisted");
        }
        self.registry.with(|registry| {
            let store = store
                .lock()
                .map_err(|_| anyhow::anyhow!("native store poisoned"))?;
            for row in registry.list() {
                if row.execution.kind != proto::payload::ExecutionKind::Native {
                    continue;
                }
                let binding = row
                    .execution
                    .native_binding
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("native registry identity missing"))?;
                let key = crate::native::NativeKey {
                    execution_owner_id: row.execution.execution_owner_id.clone(),
                    harness_session_id: binding.harness_session_id.clone(),
                    native_agent_id: binding.native_agent_id.clone(),
                };
                let committed = store.get(&key).ok_or_else(|| {
                    anyhow::anyhow!("native registry identity lacks durable binding")
                })?;
                if committed.model_id != row.model_id {
                    anyhow::bail!("native registry identity disagrees with its binding");
                }
                if committed.generation != row.execution.native_generation {
                    tracing::warn!(model_id = %row.model_id, "a native row's generation disagrees with its binding");
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    /// A child appeared, or its state moved.
    pub(super) fn on_native_child(
        &self,
        owner: &str,
        envelope: &NativeEventEnvelope,
        epoch: Option<u64>,
    ) -> anyhow::Result<()> {
        let NativeEventKind::Child {
            parent,
            label,
            name,
            state,
        } = &envelope.event
        else {
            anyhow::bail!("not a native child event");
        };
        let gate = self.stop_gate(owner);
        let _owner_gate = gate.lock().expect("owner lifecycle gate");
        let _owner_claim = self.resident_lifecycle_lock(owner)?;
        self.validate_native_envelope(owner, envelope, epoch)?;
        self.registry.with(|registry| {
            let record = registry
                .get(owner)
                .ok_or_else(|| anyhow::anyhow!("owner missing"))?;
            if !matches!(
                record.state,
                crate::registry::ResidentState::Running | crate::registry::ResidentState::Starting
            ) || record.execution.owner_hard_stop_intent.is_some()
            {
                anyhow::bail!("native child owner is not available");
            }
            Ok(())
        })?;
        let key = NativeKey {
            execution_owner_id: owner.into(),
            harness_session_id: envelope.harness_session_id.clone(),
            native_agent_id: envelope.native_agent_id.clone(),
        };
        let now = proto::frame::now_ms();
        let _serial = self
            .native_projection_gate
            .lock()
            .expect("native projection gate");
        let bound = {
            let store = self
                .native_store
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("native store missing"))?
                .lock()
                .map_err(|_| anyhow::anyhow!("native store poisoned"))?;
            let parent_thread = parent
                .clone()
                .unwrap_or_else(|| envelope.harness_session_id.clone());
            let existing = store.get(&key);
            if existing.as_ref().is_some_and(|row| row.tombstoned) {
                anyhow::bail!("native child is retired");
            }
            let first_sight = existing.is_none();
            // Binds on first sight; on a known child it refreshes only the
            // display fields the harness restated, and refuses a new parent.
            let bound = store.bind_child(
                key.clone(),
                &parent_thread,
                name.clone(),
                label.clone(),
                now,
            )?;
            let event = lifecycle_event(bound.state, *state, first_sight);
            if let Some(event) = event {
                store.apply(&key, bound.generation, event, now)?;
            }
            store
                .get(&key)
                .ok_or_else(|| anyhow::anyhow!("native binding vanished"))?
        };
        self.project_child(&bound)?;
        self.registry.with(|registry| {
            let previous = registry
                .get(&bound.model_id)
                .map_or(0, |row| row.last_trace_ts);
            if now > previous {
                registry.touch_trace(&bound.model_id, now)?;
            }
            Ok(())
        })?;
        self.publish_models_now();
        Ok(())
    }

    /// One harness record: the named child's when the key is bound and not
    /// retired, the owner's unidentified channel's otherwise.
    pub(super) fn on_native_record(
        &self,
        owner: &str,
        envelope: &NativeEventEnvelope,
        epoch: Option<u64>,
    ) -> anyhow::Result<()> {
        let NativeEventKind::Record { record } = &envelope.event else {
            anyhow::bail!("not a native record");
        };
        self.validate_native_envelope(owner, envelope, epoch)?;
        // A Codex sub-agent's aggregated turn diff restates every per-file
        // change of its turn, and is resent whole after each step; the shim
        // drops it. A resident keeps the shim binary it started with, so one
        // running from before that drop existed still sends it here. Every
        // record on this path is a sub-agent's or unattributed, never the
        // owner's own, so dropping the method here loses nothing the
        // per-file records do not already carry.
        if record.get("method").and_then(serde_json::Value::as_str) == Some("turn/diff/updated") {
            return Ok(());
        }
        let child = if envelope.native_agent_id == crate::native::UNIDENTIFIED_AGENT {
            None
        } else {
            let key = NativeKey {
                execution_owner_id: owner.into(),
                harness_session_id: envelope.harness_session_id.clone(),
                native_agent_id: envelope.native_agent_id.clone(),
            };
            self.native_store
                .as_ref()
                .and_then(|store| store.lock().ok()?.get(&key))
                .filter(|row| !row.tombstoned)
                .filter(|row| {
                    self.registry
                        .with(|registry| Ok(registry.get(&row.model_id).is_some()))
                        .unwrap_or(false)
                })
                .map(|row| row.model_id)
        };
        let (channel, model_id) = match &child {
            Some(child) => (format!("trace/{child}"), child.clone()),
            None => (format!("native-unattributed/{owner}"), owner.to_owned()),
        };
        let now = proto::frame::now_ms();
        self.outbox.publish(
            &self.store,
            super::frame(
                &channel,
                Some(&model_id),
                "trace",
                crate::trace_images::without_images(record.clone()),
            ),
        )?;
        if let Some(child) = child {
            self.registry.with(|registry| {
                let previous = registry.get(&child).map_or(0, |row| row.last_trace_ts);
                if now > previous {
                    registry.touch_trace(&child, now)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Claude children this daemon never saw, from the transcripts the harness
    /// keeps beside the owner's: a pick-up after a session was carried on at a
    /// keyboard. Each new agent becomes a row below the parent its own
    /// `.meta.json` names, in the state "unknown" (nothing says how it ended),
    /// and its words land in its own conversation at the harness's own times.
    /// An agent already bound is left alone: what it said live is already on
    /// its channel. Bounded, and silent on anything unreadable.
    pub(super) fn backfill_claude_children(
        &self,
        owner: &str,
        session: &str,
        main: &std::path::Path,
    ) {
        let dir = main.with_file_name(session).join("subagents");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            if found.len() >= MAX_BACKFILL_CHILDREN {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(agent) = name
                .strip_prefix("agent-")
                .and_then(|n| n.strip_suffix(".jsonl"))
            else {
                continue;
            };
            if !crate::claude_native::component(agent) {
                continue;
            }
            let meta: serde_json::Value =
                std::fs::read(dir.join(format!("agent-{agent}.meta.json")))
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .unwrap_or_default();
            found.push((
                meta["spawnDepth"].as_u64().unwrap_or(1),
                agent.to_owned(),
                meta,
            ));
        }
        // Parent-first: a grandchild binds only below a parent already bound.
        found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        for (_, agent, meta) in found {
            if let Err(error) = self.backfill_one(owner, session, &dir, &agent, &meta) {
                tracing::warn!(owner, agent, %error, "a sub-agent from the transcript could not be carried across");
            }
        }
    }

    fn backfill_one(
        &self,
        owner: &str,
        session: &str,
        dir: &std::path::Path,
        agent: &str,
        meta: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let key = NativeKey {
            execution_owner_id: owner.into(),
            harness_session_id: session.into(),
            native_agent_id: agent.into(),
        };
        let path = dir.join(format!("agent-{agent}.jsonl"));
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.len() > super::transcript::MAX_TRANSCRIPT_BYTES {
            anyhow::bail!("not a readable transcript file");
        }
        let parent = meta["parentAgentId"]
            .as_str()
            .filter(|p| crate::claude_native::component(p))
            .unwrap_or(session)
            .to_owned();
        let description = meta["description"].as_str().map(str::to_owned);
        // Already bound: what it said is already on its channel.
        if self
            .native_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("native store missing"))?
            .lock()
            .map_err(|_| anyhow::anyhow!("native store poisoned"))?
            .get(&key)
            .is_some()
        {
            return Ok(());
        }
        // Words first, binding after: a pass that fails part-way leaves no
        // binding, so the next pick-up carries the child again (a visible
        // repeat) rather than never carrying the rest of it.
        let model_id = key.stable_id();
        let channel = format!("trace/{model_id}");
        let mut last = 0;
        let text = std::fs::read_to_string(&path)?;
        for record in text
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        {
            if !matches!(record["type"].as_str(), Some("user" | "assistant")) {
                continue;
            }
            let at = record["timestamp"]
                .as_str()
                .and_then(crate::claude_native::timestamp_ms)
                .unwrap_or_else(proto::frame::now_ms);
            // The opening prompt is the task its parent gave it.
            let body = match record["message"]["content"].as_str() {
                Some(prompt) if record["type"] == "user" && record["parentUuid"].is_null() => {
                    serde_json::json!({
                        "type": "system", "subtype": "task_started", "task_type": "local_agent",
                        "task_id": agent, "description": description, "prompt": prompt,
                    })
                }
                _ => record,
            };
            let body = crate::trace_images::without_images(body);
            let mut frame = super::frame(&channel, Some(&model_id), "trace", body);
            frame.ts = at;
            self.outbox.publish(&self.store, frame)?;
            last = last.max(at);
        }
        let bound = {
            let _serial = self
                .native_projection_gate
                .lock()
                .expect("native projection gate");
            let store = self
                .native_store
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("native store missing"))?
                .lock()
                .map_err(|_| anyhow::anyhow!("native store poisoned"))?;
            let label = description
                .clone()
                .filter(|d| proto::payload::valid_native_task_label(d));
            let name = description.clone().map(|d| {
                d.chars()
                    .take(proto::action::MAX_RESIDENT_NAME_CHARS)
                    .collect()
            });
            let now = proto::frame::now_ms();
            let bound = store.bind_child(key.clone(), &parent, name, label, now)?;
            store.apply(&key, bound.generation, NativeLifecycleEvent::Unknown, now)?;
            store
                .get(&key)
                .ok_or_else(|| anyhow::anyhow!("native binding vanished"))?
        };
        self.project_child(&bound)?;
        if last > 0 {
            self.registry
                .with(|registry| registry.touch_trace(&bound.model_id, last))?;
        }
        Ok(())
    }

    /// The registry row for a durable binding: created below its parent, or
    /// brought to the binding's state and generation.
    pub(super) fn project_child(
        &self,
        bound: &crate::native::NativeBindingRecord,
    ) -> anyhow::Result<()> {
        self.registry
            .with(|registry| Self::project_child_in_registry(registry, bound))
    }

    fn project_child_in_registry(
        registry: &mut crate::registry::Registry,
        bound: &crate::native::NativeBindingRecord,
    ) -> anyhow::Result<()> {
        let parent = bound
            .parent_thread_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("native binding has no parent"))?;
        // Behind by more than one generation is a projection that failed
        // earlier; each adoption moves the row by one, so catch up first.
        while let Some(current) = registry
            .get(&bound.model_id)
            .map(|row| row.execution.native_generation)
            .filter(|g| *g + 1 < bound.generation)
        {
            let observation = crate::registry::NativeObservation {
                scope: bound.scope,
                state: bound.state,
                capabilities: bound.capabilities,
                display_name_hint: None,
                reported_cwd: None,
                new_activation: true,
            };
            let (_, moved) =
                registry.adopt_native_below(bound.key.clone(), observation, parent, |_| {
                    crate::registry::NativeAdmission::Allowed
                })?;
            if moved <= current {
                anyhow::bail!("native registry generation did not advance");
            }
        }
        let current = registry
            .get(&bound.model_id)
            .map(|row| row.execution.native_generation);
        let (id, generation) = registry.adopt_native_below(
            bound.key.clone(),
            crate::registry::NativeObservation {
                scope: bound.scope,
                state: bound.state,
                capabilities: bound.capabilities,
                display_name_hint: bound.display_name_hint.clone(),
                reported_cwd: None,
                new_activation: current.is_some_and(|g| g < bound.generation),
            },
            parent,
            |_| crate::registry::NativeAdmission::Allowed,
        )?;
        if id != bound.model_id || generation != bound.generation {
            anyhow::bail!("native registry generation disagrees with its binding");
        }
        // The binding is the durable source; startup lands the completed
        // snapshot once, while live events keep the ordinary immediate save.
        registry.set_native_task_label(&id, bound.native_task_label.clone())?;
        Ok(())
    }
}

/// What a reported state means for a binding in `current`. A child the
/// harness reports running again after it settled is a follow-up of the same
/// conversation: a new generation, not a second child.
fn lifecycle_event(
    current: NativeState,
    reported: NativeState,
    first_sight: bool,
) -> Option<NativeLifecycleEvent> {
    let settled = matches!(
        current,
        NativeState::Completed
            | NativeState::Cancelled
            | NativeState::Failed
            | NativeState::Detached
            | NativeState::Unknown
    );
    match reported {
        NativeState::Running if settled && !first_sight => {
            Some(NativeLifecycleEvent::SnapshotActive)
        }
        NativeState::Completed if !settled => Some(NativeLifecycleEvent::Completed),
        NativeState::Failed if !settled => Some(NativeLifecycleEvent::Failed),
        NativeState::Cancelled if !settled => Some(NativeLifecycleEvent::Cancelled),
        // Listed after a restart and not running: nothing says how it ended.
        NativeState::Unknown if !settled => Some(NativeLifecycleEvent::Unknown),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::lifecycle_event;
    use crate::native::NativeLifecycleEvent as E;
    use proto::payload::NativeState as S;

    #[test]
    fn a_follow_up_reactivates_and_a_repeat_settles_nothing() {
        assert_eq!(
            lifecycle_event(S::Completed, S::Running, false),
            Some(E::SnapshotActive)
        );
        assert_eq!(lifecycle_event(S::Running, S::Running, false), None);
        assert_eq!(
            lifecycle_event(S::Running, S::Completed, false),
            Some(E::Completed)
        );
        assert_eq!(lifecycle_event(S::Completed, S::Completed, false), None);
        assert_eq!(
            lifecycle_event(S::Running, S::Cancelled, true),
            Some(E::Cancelled)
        );
        assert_eq!(
            lifecycle_event(S::Detached, S::Running, false),
            Some(E::SnapshotActive)
        );
        assert_eq!(
            lifecycle_event(S::Running, S::Unknown, true),
            Some(E::Unknown)
        );
        assert_eq!(lifecycle_event(S::Completed, S::Unknown, false), None);
    }
}
