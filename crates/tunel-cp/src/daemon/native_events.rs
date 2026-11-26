//! Native children, as the harness announces them in its own output. The shim
//! derives each child's key from the harness's stream. This module checks
//! that the event comes from the owner it names, keeps the durable binding,
//! projects the registry row, and appends each record to the child's
//! conversation or, when no child key could be derived, to the owner's
//! unidentified channel. A child's record is never appended to the owner's
//! own channel.

use super::{Cp, DaemonParts};
use crate::native::{NativeEventEnvelope, NativeEventKind, NativeKey, NativeLifecycleEvent};
use proto::payload::NativeState;

/// The maximum number of child transcripts one pick-up imports.
const MAX_BACKFILL_CHILDREN: usize = 256;

impl Cp {
    pub(super) fn native_delegation_record(
        &self,
        owner: &str,
        record: serde_json::Value,
    ) -> anyhow::Result<serde_json::Value> {
        let item = &record["item"];
        // A record with no item id still goes through the sanitised path
        // below. A missing identity never lets the raw payload stay in the
        // parent's trace.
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
        let natives = self.daemon().ok().map(DaemonParts::natives);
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
            let Some(store) = natives else {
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
        // An allowlist of fields, so a field a future harness adds cannot
        // copy hidden child transcript into the parent's lifecycle record.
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
        let Some(store) = self.daemon().ok().map(DaemonParts::natives) else {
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
                // Projects parents before children, whatever the order of the
                // hashed child keys. A pass that projects nothing ends the
                // loop.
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
                            // A binding that no longer projects (for example,
                            // its owner's session has changed) gets no row and
                            // is logged. It must never stop the daemon from
                            // starting, because a refused start takes the
                            // tunnel down with it.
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
        // This pass only reads, so it needs no projection gate. It checks each
        // native row against its binding and changes neither.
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

    /// Applies a harness report that a child appeared or changed state.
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
        let gate = self.lifecycle.gate(owner);
        let owner_local = gate.lock();
        let _owner_claim = owner_local.flock(&self.cfg.store_dir)?;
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
        let natives = self
            .daemon()
            .map_err(|not| not.saying("native store missing"))?
            .natives();
        let serial = natives.project();
        let bound = {
            let store = natives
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
            // Binds a child reported for the first time. For a known child it
            // refreshes only the display fields the harness restated, and
            // refuses a different parent.
            let bound = store.bind_child(
                &serial,
                key.clone(),
                &parent_thread,
                name.clone(),
                label.clone(),
                now,
            )?;
            let event = lifecycle_event(bound.state, *state, first_sight);
            if let Some(event) = event {
                store.apply(&serial, &key, bound.generation, event, now)?;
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

    /// Appends one harness record to the named child's channel when the key
    /// is bound and not retired, and to the owner's unidentified channel
    /// otherwise.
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
        // change of its turn and is resent whole after each step, so the shim
        // drops it. A resident keeps the shim binary it started with, and a
        // shim built before that drop was added still sends the diff here.
        // Every record on this path belongs to a sub-agent or is
        // unattributed, never the owner's own, so dropping the method here
        // loses nothing that the per-file records do not already carry.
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
            self.daemon()
                .ok()
                .map(DaemonParts::natives)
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

    /// Imports the Claude children this daemon never received, from the
    /// transcripts the harness keeps beside the owner's. This happens on a
    /// pick-up after the session continued at a keyboard. Each new agent gets
    /// a row below the parent its `.meta.json` names, in the state "unknown"
    /// (no record states how it ended), and its messages are appended to its
    /// own conversation with the harness's timestamps. An agent that already
    /// has a binding is skipped, because its live records are already on its
    /// channel. At most `MAX_BACKFILL_CHILDREN` are imported. An unreadable
    /// file is logged or skipped and never fails the pick-up.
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
        // Sorted by spawn depth, so parents are bound first. A grandchild binds
        // only below a parent that is already bound.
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
        // A bound child is skipped, because its records are already on its
        // channel.
        if self
            .daemon()
            .map_err(|not| not.saying("native store missing"))?
            .natives()
            .lock()
            .map_err(|_| anyhow::anyhow!("native store poisoned"))?
            .get(&key)
            .is_some()
        {
            return Ok(());
        }
        // The records are appended before the binding is written. A pass that
        // fails part-way leaves no binding, so the next pick-up imports the
        // child again (a visible repeat) rather than never importing the
        // rest.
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
            // The opening prompt is the task the parent gave the child.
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
            let natives = self
                .daemon()
                .map_err(|not| not.saying("native store missing"))?
                .natives();
            let serial = natives.project();
            let store = natives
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
            let bound = store.bind_child(&serial, key.clone(), &parent, name, label, now)?;
            store.apply(
                &serial,
                &key,
                bound.generation,
                NativeLifecycleEvent::Unknown,
                now,
            )?;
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

    /// Projects a durable binding into the registry: creates the row below its
    /// parent, or brings an existing row to the binding's state and
    /// generation.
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
        // A row more than one generation behind means an earlier projection
        // failed. Each adoption advances the row by one generation, so the
        // loop catches up first.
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
        // The binding is the durable source of the label. At startup the
        // registry saves the completed snapshot once, and a live event saves
        // immediately as usual.
        registry.set_native_task_label(&id, bound.native_task_label.clone())?;
        Ok(())
    }
}

/// Maps a reported state to the lifecycle event for a binding in `current`.
/// A child the harness reports running again after it settled is a follow-up
/// in the same conversation, so it gets a new generation, not a second row.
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
        // A child listed after a restart and not running: no record states how
        // it ended.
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
