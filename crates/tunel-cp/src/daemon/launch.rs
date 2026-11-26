//! Launching a resident: the options a launch carries, the launch spec,
//! and the wire entry points that start one.

use super::{
    launch_models, launch_refusal, new_authority_generation, resident_ops, Cp, LaunchModel,
    Launched,
};
use crate::launcher::{LaunchSpec, Liveness};
use crate::lifecycle;
use crate::registry::{ResidentRecord, ResidentState};
use anyhow::Context as _;
use proto::frame::now_ms;
use proto::harness::Harness;
use std::path::Path;

pub(super) struct LaunchOptions {
    pub(super) prompt: Option<String>,
    pub(super) resume: Option<String>,
    pub(super) harness_model: Option<String>,
    pub(super) provider: Option<proto::harness::Provider>,
    pub(super) authority_generation: Option<String>,
    pub(super) authority_policy: Option<crate::grant::AuthorityPolicy>,
}

struct ResidentIdentity<'a> {
    name: Option<&'a str>,
    coordinator: bool,
    parent_id: Option<&'a str>,
    origin: proto::payload::ResidentOrigin,
    /// The provider and model, as the launch named them. Both are written to
    /// the record at launch, so every relaunch uses them.
    provider: Option<proto::harness::Provider>,
    harness_model: Option<&'a str>,
}

/// Parses a launch's provider and model, or returns the clause the launch is
/// refused with.
///
/// The provider arrives as a word, so a word this build does not recognise
/// reaches this function and is refused with a reason rather than failing to
/// parse earlier. Only [`launch_models::row_for`] decides which harness and
/// provider form a row, the same parse a `launch_models` request gets. A
/// model with no provider is kept as named, and a blank model means none.
fn launch_provider<'a>(
    harness: Harness,
    model: LaunchModel<'a>,
) -> anyhow::Result<(crate::launch_models::LaunchRow, Option<&'a str>)> {
    let harness_model = model.harness_model.filter(|m| !m.trim().is_empty());
    let Some(row) = launch_models::row_for(harness, model.provider) else {
        return Err(anyhow::anyhow!(
            "provider {:?} cannot serve a {} launch",
            model.provider.unwrap_or_default(),
            harness.as_str()
        )
        .context(launch_refusal::BAD_PROVIDER));
    };
    if let (Some(provider), None) = (row.provider, harness_model) {
        return Err(
            anyhow::anyhow!("a launch on {} named no model", provider.as_str())
                .context(launch_refusal::NO_MODEL),
        );
    }
    Ok((row, harness_model))
}

impl Cp {
    pub(super) fn launch_spec_for(
        &self,
        model_id: &str,
        dir: &Path,
        harness: Harness,
        options: LaunchOptions,
    ) -> LaunchSpec {
        LaunchSpec {
            model_id: model_id.to_string(),
            unit: crate::launcher::unit_for(model_id),
            dir: dir.to_path_buf(),
            resident_bin: self.cfg.resident_bin.clone(),
            harness_bin: self.harness_bin(harness).to_string(),
            harness,
            adapter_socket: self.cfg.adapter_socket.clone(),
            tunnel_socket: self.cfg.tunnel_socket.clone(),
            registry_path: self.cfg.registry_path.clone(),
            store_dir: self.cfg.store_dir.clone(),
            user: self.user.clone(),
            home: self.home.clone(),
            prompt: options.prompt,
            resume: options.resume,
            allowed_tools: self.cfg.allowed_tools.clone(),
            harness_model: options.harness_model,
            provider: options.provider,
            authority_generation: options.authority_generation,
            authority_policy: options.authority_policy,
            limits: self.cfg.resident_limits(),
            sandbox_bin: self.sandbox_bin.clone(),
        }
    }

    pub(super) fn baseline_authority_policy(
        &self,
        dir: &Path,
        harness: Harness,
    ) -> anyhow::Result<crate::grant::AuthorityPolicy> {
        let spec = self.launch_spec_for(
            "authority-policy",
            dir,
            harness,
            LaunchOptions {
                prompt: None,
                resume: None,
                harness_model: None,
                provider: None,
                authority_generation: None,
                authority_policy: None,
            },
        );
        crate::launcher::baseline_authority_policy(&spec)
    }

    /// A relaunch carries only the authority that an earlier registration of
    /// the current generation established. Rows from before authority
    /// generations still get the baseline systemd mounts, but no authority
    /// revision is invented for them.
    pub(super) fn relaunch_authority(
        &self,
        record: &ResidentRecord,
    ) -> anyhow::Result<(Option<String>, Option<crate::grant::AuthorityPolicy>)> {
        if let Some(effective) = record.execution.authority.effective.as_ref() {
            return Ok((
                Some(new_authority_generation()),
                Some(effective.with_resolved_sandbox(crate::grant::ResolvedSandbox::Unknown)?),
            ));
        }
        Ok((
            None,
            Some(self.baseline_authority_policy(&record.dir, record.harness)?),
        ))
    }

    /// Starts a Claude resident: [`start_resident_as`](Self::start_resident_as)
    /// with the default harness. It has its own name because most callers are
    /// tests that do not care about the harness, and passing one through each
    /// of them would add nothing.
    pub fn start_resident(
        &self,
        dir: &Path,
        mandate_path: &Path,
        prompt: Option<&str>,
    ) -> anyhow::Result<String> {
        self.start_resident_as(dir, mandate_path, prompt, Harness::ClaudeCode)
    }

    /// Starts a resident on the named harness. A launch from a phone calls it
    /// with the values the operator signed.
    pub fn start_resident_as(
        &self,
        dir: &Path,
        mandate_path: &Path,
        prompt: Option<&str>,
        harness: Harness,
    ) -> anyhow::Result<String> {
        self.start_resident_with_identity(
            dir,
            mandate_path,
            prompt,
            harness,
            ResidentIdentity {
                name: None,
                coordinator: false,
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                provider: None,
                harness_model: None,
            },
        )
        // A start at the desk reports a missing sandbox with the same sentence
        // the phone shows, keeping the technical cause beneath it in the error
        // chain.
        .map_err(|err| {
            if crate::sandbox_policy::SandboxUnavailable::in_chain(&err) {
                err.context(launch_refusal::SANDBOX)
            } else {
                err
            }
        })
    }

    fn start_resident_with_identity(
        &self,
        dir: &Path,
        mandate_path: &Path,
        prompt: Option<&str>,
        harness: Harness,
        identity: ResidentIdentity<'_>,
    ) -> anyhow::Result<String> {
        let _resource_admission = self.acquire_resident_admission()?;
        // The directory is canonicalized before the occupancy check, so two
        // symlink paths to the same working directory are counted as one.
        let dir = dir
            .canonicalize()
            .with_context(|| format!("the directory {} could not be resolved", dir.display()))?;
        let dir = dir.as_path();
        let memory_max_bytes = resident_ops::parse_memory_max(&self.cfg.memory_max)
            .context("the configured MemoryMax cannot be bounded")?;
        let (authority_generation, authority_policy) = if self.launcher.attests_authority_policy() {
            (
                Some(new_authority_generation()),
                Some(self.baseline_authority_policy(dir, harness)?),
            )
        } else {
            (None, None)
        };
        // The record is registered before the launch, so each launch attempt
        // has a stop target. A shared directory groups residents into a
        // workspace and grants no exclusive ownership: independent residents
        // have distinct units and traces, and the operator remains
        // responsible for shared files.
        //
        // No resident count or delegation budget limits an operator launch.
        // Those limits stop an unattended model from starting residents
        // without bound. An operator requesting one more resident is not that
        // case, and each unit still runs under its own systemd ceilings.
        let model_id = self.registry.with(|registry| {
            let mut make = |model_id: &str| ResidentRecord {
                model_id: model_id.to_string(),
                // The registry and the launcher must derive the same unit name.
                unit: crate::launcher::unit_for(model_id),
                dir: dir.to_path_buf(),
                mandate_path: mandate_path.to_path_buf(),
                session_id: None,
                state: ResidentState::Starting,
                last_trace_ts: now_ms(),
                disk_bytes: 0,
                reason: None,
                created_at: now_ms(),
                state_since: now_ms(),
                legacy_declared_at: None,
                // A new record has no history, so no trace mark is pending.
                marks_owed: Vec::new(),
                // No transcript has been imported and none is pending: a new
                // resident has produced no output anywhere, and a first launch
                // is not a pick-up of a period held at a keyboard.
                imported_through: None,
                import_owed: None,
                // No turn has been observed, because the resident has not run
                // one yet.
                last_seen_turn_id: None,
                // The model the launch named, if any. A launch that named none
                // runs on the harness's own configured default, which is the
                // operator's choice made outside the tunnel, and a name
                // invented here would override it. A named model is written
                // now, not only after a switch, so a pick-up of a session that
                // was never switched keeps that model.
                harness_model: identity.harness_model.map(str::to_string),
                provider: identity.provider,
                name: String::new(),
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                capabilities: proto::payload::ResidentCapabilities {
                    coordinator: identity.coordinator,
                    can_spawn: false,
                },
                execution: Default::default(),
                // The harness the operator signed for, written where every
                // later resume, handoff and confinement decision reads it.
                harness,
            };
            // An operator launch with no name is named after its folder. The
            // name is chosen here, inside the transaction that reserves it, so
            // two unnamed launches into one folder cannot both receive the
            // same free name.
            let operator_unnamed = identity.name.is_none()
                && identity.parent_id.is_none()
                && identity.origin == proto::payload::ResidentOrigin::Operator;
            let default_name = operator_unnamed
                .then(|| registry.default_resident_name(dir))
                .flatten();
            let id = if let Some(name) = identity.name.or(default_name.as_deref()) {
                registry.reserve_named(
                    dir,
                    name,
                    identity.parent_id,
                    identity.origin,
                    proto::payload::ResidentCapabilities {
                        coordinator: identity.coordinator,
                        can_spawn: false,
                    },
                    &mut make,
                )?
            } else {
                if identity.parent_id.is_some()
                    || identity.origin != proto::payload::ResidentOrigin::Operator
                {
                    anyhow::bail!("spawned residents require an explicit name");
                }
                registry.reserve_legacy_named(
                    dir,
                    proto::payload::ResidentCapabilities {
                        coordinator: identity.coordinator,
                        can_spawn: false,
                    },
                    &mut make,
                )?
            };
            registry.set_memory_max_bytes(&id, Some(memory_max_bytes))?;
            if let (Some(generation), Some(policy)) = (&authority_generation, &authority_policy) {
                registry.set_launch_authority(&id, generation, policy.clone())?;
            }
            Ok(id)
        })?;
        if let Err(err) = self.launch_reserved_resident(
            &_resource_admission,
            &model_id,
            dir,
            harness,
            LaunchOptions {
                prompt: prompt.map(str::to_string),
                resume: None,
                harness_model: identity.harness_model.map(str::to_string),
                provider: identity.provider,
                authority_generation,
                authority_policy,
            },
        ) {
            self.free_refused_launch(&model_id);
            return Err(err);
        }
        Ok(model_id)
    }

    /// Removes the row an operator launch reserved, once the launch has
    /// failed and the launcher confirms its unit is gone. Nothing ran, so the
    /// row would only block its name from reuse. Without that confirmation
    /// the row stays, because it is the stop target for anything the launch
    /// may have left running. The removal goes through `forget`, with all its
    /// refusals, and any answer other than `forgotten` leaves the row
    /// unchanged. The caller still returns the launch's own error.
    fn free_refused_launch(&self, model_id: &str) {
        let unit = crate::launcher::unit_for(model_id);
        if self.launcher.liveness(&unit) != Liveness::Gone {
            return;
        }
        match self.forget_resident(model_id) {
            Ok("forgotten") => self.publish_models_now(),
            Ok(answer) => tracing::warn!(
                model_id,
                answer,
                "a launch that never started could not be removed; its row stays"
            ),
            Err(err) => tracing::warn!(
                model_id,
                error = %err,
                "a launch that never started could not be removed; its row stays"
            ),
        }
    }

    /// The launcher entry shared by operator launches and independently
    /// spawned residents. Callers hold process admission across the identity
    /// and authority writes and this launch. Reading again a rollout proof
    /// left by an exited daemon after those writes would cancel an already
    /// admitted operation halfway through.
    pub(super) fn launch_reserved_resident(
        &self,
        _admission: &crate::resident_slice::ProcessAdmission,
        model_id: &str,
        dir: &Path,
        harness: Harness,
        options: LaunchOptions,
    ) -> anyhow::Result<()> {
        let launched = self
            .launcher
            .launch(&self.launch_spec_for(model_id, dir, harness, options));
        if let Err(err) = launched {
            // The failed attempt keeps its record, but must not stay
            // `Starting` forever. The launcher's liveness result decides
            // between a resident confirmed down and one whose unit could not
            // be read. `Stopped` authorizes resume and irreversible removal,
            // and a launch that reported failure may still have left a process
            // running. The probe runs before the registry transaction, because
            // the registry lock blocks every other writer while held.
            let liveness = self.launcher.liveness(&crate::launcher::unit_for(model_id));
            let _ = self.registry.with(|registry| {
                registry
                    .apply(
                        model_id,
                        &lifecycle::Event::StartupDeadlinePassed { liveness },
                    )
                    .map(|_| ())
            });
            // The failed launch still has a pending trace mark stating that
            // this session never started, so it is drained now.
            self.drain_owed(model_id);
            return Err(err);
        }
        Ok(())
    }

    /// Starts a Claude resident without a prompt, recording the conventional
    /// mandate path. It serves callers that name no harness.
    ///
    /// Only `testing::launch_from_wire` calls it, so a build without that
    /// feature has no caller. It is marked `allow(dead_code)` rather than
    /// removed because the tests that use it are the containment suite for
    /// device-supplied launch paths, and they test the call without a
    /// harness.
    #[cfg_attr(not(feature = "testing"), allow(dead_code))]
    pub(crate) fn launch_from_wire(&self, requested: &str, create: bool) -> anyhow::Result<String> {
        self.launch_from_wire_as(requested, create, Harness::ClaudeCode)
    }

    /// Same as `launch_from_wire`, for the harness the device signed for.
    pub(crate) fn launch_from_wire_as(
        &self,
        requested: &str,
        create: bool,
        harness: Harness,
    ) -> anyhow::Result<String> {
        self.launch_from_wire_named_as(
            requested,
            create,
            harness,
            None,
            false,
            LaunchModel::default(),
        )
        .map(|launched| launched.model_id)
    }

    pub(crate) fn launch_from_wire_named_as(
        &self,
        requested: &str,
        create: bool,
        harness: Harness,
        name: Option<&str>,
        coordinator: bool,
        model: LaunchModel<'_>,
    ) -> anyhow::Result<Launched> {
        self.ensure_resident_launch_allowed()?;
        let (row, harness_model) = launch_provider(harness, model)?;
        // The model is checked against the last offer cached in memory for
        // this row. The check queries neither a harness nor Ollama, so a
        // launch never waits on either. A row never queried, or one whose
        // offer was incomplete, is not checked.
        if let Some(harness_model) = harness_model {
            if self
                .usage
                .launch_models()
                .check_offered(row, harness_model)
                .is_err()
            {
                return Err(anyhow::anyhow!(
                    "{harness_model:?} is not in the {} row's last offer",
                    row.key()
                )
                .context(proto::payload::LaunchRefusal::ModelNotOffered.as_wire()));
            }
        }
        // A blank name means no name. The app sends the trimmed input, so an
        // empty field arrives as `Some("")` and means "name it after the
        // folder", not a name to refuse.
        let name = name.filter(|n| !n.trim().is_empty());
        // A launch must name the directory it may write. An empty path must not
        // default to the root.
        if requested.is_empty() {
            return Err(anyhow::anyhow!("a launch must name a directory")
                .context(launch_refusal::NO_FOLDER));
        }
        if coordinator {
            let codex_version_supported = match harness {
                Harness::ClaudeCode => crate::mcp::claude_mcp_supported(self.harness_bin(harness)),
                Harness::Codex => crate::mcp::codex_mcp_supported(self.harness_bin(harness)),
            };
            if !crate::mcp::resident_mcp_enabled(
                harness,
                codex_version_supported,
                crate::mcp::synthetic_mcp_relay_enabled(),
            ) {
                return Err(anyhow::anyhow!(
                    "coordinator launch requires a harness whose --version answers in time with a first line naming it (codex-cli <version> or <version> (Claude Code))"
                )
                .context(launch_refusal::NOT_A_COORDINATOR));
            }
        }
        let root = self.cfg.browse_root.as_deref().ok_or_else(|| {
            anyhow::anyhow!("no browsable root is configured on this server")
                .context(launch_refusal::NOT_SET_UP)
        })?;
        let path = crate::browse::resolve_within(root, requested).map_err(|err| {
            let clause = if err.downcast_ref::<crate::browse::OutsideRoot>().is_some() {
                launch_refusal::OUTSIDE
            } else {
                launch_refusal::UNUSABLE
            };
            err.context(clause)
        })?;
        if !path.exists() {
            if !create {
                return Err(anyhow::anyhow!("{} does not exist", path.display())
                    .context(launch_refusal::MISSING));
            }
            std::fs::create_dir_all(&path)
                .with_context(|| format!("creating {}", path.display()))
                .context(launch_refusal::NOT_CREATED)?;
        } else if !path.is_dir() {
            return Err(anyhow::anyhow!("{} is not a directory", path.display())
                .context(launch_refusal::NOT_A_FOLDER));
        }
        // Containment is checked again after creation, because the previously
        // absent last component may have been replaced by a symlink. This
        // narrows, but does not close, the path race before the sandbox
        // resolves its writable paths.
        let path = path.canonicalize().context(launch_refusal::UNUSABLE)?;
        // The device is told the path it requested. A resolved target outside
        // the root is logged on the server only.
        if let Err(err) = crate::browse::within_root(root, &path) {
            tracing::warn!(
                requested,
                resolved = %path.display(),
                error = %err,
                "a launch resolved outside the browsable root after the directory was prepared"
            );
            return Err(anyhow::anyhow!("{requested} is outside the browsable root")
                .context(launch_refusal::OUTSIDE));
        }
        let mandate = path.join("agents/mandate.md");
        self.start_resident_with_identity(
            &path,
            &mandate,
            None,
            harness,
            ResidentIdentity {
                name,
                coordinator,
                parent_id: None,
                origin: proto::payload::ResidentOrigin::Operator,
                provider: row.provider,
                harness_model,
            },
        )
        .map(|model_id| Launched {
            model_id,
            row,
            harness_model: harness_model.map(str::to_string),
        })
        .map_err(|err| {
            let clause = if err
                .downcast_ref::<crate::sandbox_policy::SandboxUnavailable>()
                .is_some()
            {
                launch_refusal::SANDBOX
            } else if err.downcast_ref::<crate::registry::NameTaken>().is_some() {
                launch_refusal::NAME_TAKEN
            } else if matches!(
                err.downcast_ref::<crate::registry::NameError>(),
                Some(crate::registry::NameError::TooLong { .. })
            ) {
                launch_refusal::NAME_TOO_LONG
            } else {
                launch_refusal::FAILED
            };
            err.context(clause)
        })
    }
}
