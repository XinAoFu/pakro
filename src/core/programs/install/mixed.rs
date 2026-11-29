//! PyPI wheels and source builds resolved against held Conda distributions.
use std::collections::{BTreeMap, BTreeSet};

use eyre::{ContextCompat, Result, ensure};
use pakro_resolver::python_native::CandidateKey;
use sha2::{Digest as _, Sha256};

use crate::libraries::language::identity::IdentityLimits;
use crate::libraries::language::lease::LanguageLease;
use crate::libraries::package::identity::{
    PackageIdentityInput, PackageInstanceId, PackageRole, SourceIdentity,
};
use crate::libraries::package::lease::PackageLease;
use crate::libraries::package::manifest::PackageFacts;
use crate::packages::python_environment::model::{
    PackageGraphEdge, PackageGraphNode, PackageGraphRecord, PackageSourcePin, SourceBuildRecord,
};
use crate::packages::python_resolution::lock_model::{
    CondaLockGraph, ContentPin, EdgeInput, LockGraphInput, LockMarkerSemantics, LockModelLimits,
    NodeInput, PinId, PythonLockModel, RootInput,
};
use crate::packages::python_resolution::lock_session::BoundPythonLock;
use crate::packages::python_resolution::source::registry_depot::closed::{
    ClosedMixedRegistryGraph, RetainedMixedGraphEvidence, close_mixed_registry_plan,
};
use crate::packages::python_resolution::source::registry_depot::conda_metadata::CondaDistribution;
use crate::packages::python_resolution::source::registry_depot::{
    RegistryDepotContext, RegistryRootScope,
};
use crate::programs::OperationContext;

pub(crate) struct MixedWheels<'root> {
    pub graph: PackageGraphRecord,
    pub wheels: Vec<PackageLease>,
    pub evidence: RetainedMixedGraphEvidence<'root>,
    pypi_edges: Vec<(String, String, String)>,
    builds: Vec<(PinId, SourceBuildRecord)>,
    build_locators: BTreeMap<String, String>,
}

impl MixedWheels<'_> {
    /// Produce one unified schema-7 lock combining the fixed Conda graph with
    /// an ordinary PyPI LockedGraph, source-build receipts, and portable URLs.
    pub(crate) fn build_lock_model(
        &self,
        root: &BoundPythonLock,
        language: &LanguageLease,
        conda: CondaLockGraph,
        declarations: &[String],
        limits: LockModelLimits,
    ) -> Result<PythonLockModel> {
        root.recheck()?;
        self.evidence.recheck()?;
        let selected = &self.evidence.plan().selected;
        let mut pins: BTreeMap<PinId, ContentPin> = BTreeMap::new();
        let mut registry_names: BTreeMap<CandidateKey, &str> = BTreeMap::new();
        let mut node_inputs = Vec::new();
        for node in selected {
            if self.evidence.conda_owner(node.key).is_some() {
                continue;
            }
            let pin = self
                .evidence
                .registry_pin(node.key)
                .context("mixed registry pin is missing")?;
            pins.insert(pin.id(), pin.clone());
            registry_names.insert(node.key, node.name.as_str());
            node_inputs.push(NodeInput {
                name: &node.name,
                version: &node.version,
                source_pin: pin.id(),
            });
        }
        let root_inputs = self
            .evidence
            .checked()
            .roots
            .iter()
            .filter_map(|root| {
                registry_names.get(&root.to).map(|&node| RootInput {
                    declaration_index: root.declaration,
                    node,
                })
            })
            .collect::<Vec<_>>();
        let edge_inputs = self
            .pypi_edges
            .iter()
            .map(|(from, to, declaration)| EdgeInput {
                from,
                to,
                declaration,
            })
            .collect::<Vec<_>>();
        let key = super::lock::group_key(language)?;
        let runtime = super::lock::runtime_pin(language)?;
        let decl_refs = declarations.iter().map(String::as_str).collect::<Vec<_>>();
        let group = LockGraphInput {
            key: &key,
            semantics: LockMarkerSemantics::Current2026,
            runtime,
            root_declarations: &decl_refs,
            roots: &root_inputs,
            nodes: &node_inputs,
            edges: &edge_inputs,
        };
        let mut all_builds: BTreeMap<PinId, SourceBuildRecord> = root
            .model()
            .into_iter()
            .flat_map(|m| m.builds())
            .cloned()
            .collect();
        for node in &self.graph.nodes {
            if node.pin.conda.is_none()
                && let Some(record) = &node.pin.build
            {
                all_builds.insert(PinId::parse_hex(&node.source_pin)?, record.clone());
            }
        }
        for (id, record) in &self.builds {
            all_builds.insert(*id, record.clone());
        }
        let mut used: BTreeSet<PinId> = node_inputs.iter().map(|node| node.source_pin).collect();
        let mut pending: Vec<PinId> = used.iter().copied().collect();
        while let Some(id) = pending.pop() {
            if let Some(record) = all_builds.get(&id) {
                ensure!(
                    record.observation.is_some(),
                    "source build lacks original metadata observations; explicit preparation is required before producing a strict lock"
                );
                for input in record
                    .inputs
                    .iter()
                    .chain(record.observation.iter().flat_map(|o| &o.initial_inputs))
                {
                    let pin = input.content_pin()?;
                    pins.insert(pin.id(), pin.clone());
                    if used.insert(pin.id()) {
                        pending.push(pin.id());
                    }
                }
            }
        }
        let used_builds: Vec<_> = all_builds
            .into_iter()
            .filter(|(id, _)| used.contains(id))
            .collect();
        let used_pins: Vec<_> = pins
            .into_values()
            .filter(|pin| used.contains(&pin.id()))
            .collect();
        let model =
            PythonLockModel::from_parts_with_builds(&used_pins, &[group], &used_builds, limits)?
                .with_conda(conda, limits)?;

        let mut urls = self.build_locators.clone();
        for node in selected {
            if self.evidence.conda_owner(node.key).is_some() {
                continue;
            }
            let pin = self
                .evidence
                .registry_pin(node.key)
                .context("mixed registry pin is missing")?;
            let id = hex::encode(pin.id().as_bytes());
            if let Some(url) = self.evidence.registry_url(node.key) {
                if let Some(previous) = urls.get(&id) {
                    ensure!(
                        previous == url,
                        "selected source has conflicting registry URLs"
                    );
                } else {
                    urls.insert(id, url.to_owned());
                }
            }
        }
        for pin in model.pins() {
            let id = hex::encode(pin.id().as_bytes());
            if !urls.contains_key(&id) {
                let url = root
                    .model()
                    .and_then(|old| old.locator(pin.id()))
                    .context("mixed registry file has no portable locked URL")?;
                urls.insert(id, url.to_owned());
            }
        }
        let pin_ids: BTreeSet<String> = model
            .pins()
            .iter()
            .map(|pin| hex::encode(pin.id().as_bytes()))
            .collect();
        urls.retain(|id, _| pin_ids.contains(id));
        let model = model.with_locators(urls, limits)?;
        self.evidence.recheck()?;
        root.recheck()?;
        Ok(model)
    }
}

pub(crate) async fn resolve_project_wheels<'root>(
    context: &OperationContext,
    language: &LanguageLease,
    root: &'root BoundPythonLock,
    requests: &[crate::packages::PackageInstallRequest],
    fixed: Vec<CondaDistribution<'root>>,
    intent: crate::programs::shared::python_roots::PythonLockIntent,
    preferred_pins: Vec<ContentPin>,
) -> Result<MixedWheels<'root>> {
    use crate::packages::python_resolution::candidate_policy::{
        CandidatePolicy, Prereleases, Sdists, Yanked,
    };
    use crate::packages::python_resolution::source::registry_depot::RegistryEndpoint;
    use pakro_index::artifact::NetworkPolicy;
    use pakro_index::python_source::AuthScopeKey;
    use pakro_index::simple::{
        AuthOriginGrants, PythonSourceSession, SimpleFetchPolicy, SimpleIndexClient,
        SourceFileSession,
    };

    let strict = intent == crate::programs::shared::python_roots::PythonLockIntent::Preserve
        && (context.policy().locked
            || root.model().is_some_and(|model| !model.graphs().is_empty()));
    let declarations = requests
        .iter()
        .map(|request| request.requirement().map_err(|error| eyre::eyre!(error)))
        .collect::<Result<Vec<_>>>()?;
    let cache = context.requested_cache_root().join("shared-python");
    let scratch = cache.join("scratch");
    let client = SimpleIndexClient::new(
        cache.join("simple"),
        crate::programs::python::shared_registry_http_config(context.settings()),
    )?;
    let sources = context.python_sources()?;
    ensure!(
        sources.registries.len() == 1,
        "mixed PyPI resolution requires one public registry"
    );
    let registry = &sources.registries[0];
    let scope = AuthScopeKey::from_local_revision([0; 32]);
    let credentials = crate::programs::python::PublicCredentials;
    let grants = AuthOriginGrants::default();
    let route = crate::programs::python::FrozenRouter {
        settings: context.settings(),
    };
    let endpoints = [RegistryEndpoint {
        project: PythonSourceSession {
            registry,
            auth_scope: &scope,
            credentials: &credentials,
            auth_origins: &grants,
            transport: &route,
        },
        file: SourceFileSession {
            credential_ref: None,
            auth_scope: &scope,
            credentials: &credentials,
            auth_origins: &grants,
            transport: &route,
        },
    }];
    let registry_context = RegistryDepotContext {
        preferred_pins,
        client: &client,
        endpoints: &endpoints,
        source_policy: &sources.policy,
        candidate_policy: CandidatePolicy {
            prereleases: Prereleases::IfNoMatchingFinal,
            yanked: Yanked::Disallow,
            sdists: Sdists::Include,
            installed_version: None,
        },
        supported: language.target().supported(),
        environment: language.target().environment(),
        root_scope: RegistryRootScope::Environment,
        semantics: language.target().semantics(),
        fetch: SimpleFetchPolicy {
            network: if context.policy().offline {
                NetworkPolicy::Offline
            } else {
                NetworkPolicy::Allowed
            },
            refresh: intent == crate::programs::shared::python_roots::PythonLockIntent::Update,
            fresh_for: std::time::Duration::from_secs(3600),
            now: std::time::SystemTime::now(),
        },
        limits: Default::default(),
        cache_root: &cache,
        scratch_root: &scratch,
        deadline: context.policy().deadline,
        progress: None,
    };
    let mut budget = super::build::BuildBudget::new();
    let prepared = if strict {
        super::build::replay_mixed_registry(
            context,
            language,
            root,
            declarations,
            registry_context,
            fixed,
            &mut budget,
            0,
        )
        .await?
    } else {
        super::build::prepare_mixed_registry(
            context,
            language,
            root,
            declarations,
            registry_context,
            fixed,
            &mut budget,
            0,
        )
        .await?
    };
    let closed = close_mixed_registry_plan(prepared, Default::default())?;
    publish_wheels(context, language, closed, budget.records(), budget.locators())
}

fn publish_wheels<'root>(
    context: &OperationContext,
    language: &LanguageLease,
    closed: ClosedMixedRegistryGraph<'root>,
    builds: Vec<(PinId, SourceBuildRecord)>,
    build_locators: BTreeMap<String, String>,
) -> Result<MixedWheels<'root>> {
    closed.recheck()?;
    let selected = &closed.plan().selected;
    let indices: BTreeMap<_, _> = selected
        .iter()
        .enumerate()
        .map(|(i, node)| (node.key, i))
        .collect();
    let mut nodes = Vec::with_capacity(selected.len());
    let mut conda_instances = BTreeMap::new();
    let mut mapping = Vec::with_capacity(selected.len());
    for node in selected {
        if let Some(owner) = closed.conda_owner(node.key) {
            let key = owner.package().manifest().key();
            let index = if let Some(&index) = conda_instances.get(&key) {
                index
            } else {
                let index = nodes.len();
                nodes.push(PackageGraphNode::from_conda_record(
                    tree_record(owner),
                    key,
                )?);
                conda_instances.insert(key, index);
                index
            };
            mapping.push(index);
        } else {
            mapping.push(nodes.len());
            let owner = closed
                .registry_owner(node.key)
                .context("mixed registry owner is missing")?;
            let pin = owner.pin();
            nodes.push(PackageGraphNode {
                name: node.name.clone(),
                version: node.version.clone(),
                instance: [0; 32],
                source_pin: hex::encode(pin.id().as_bytes()),
                artifact: owner.output_digest().to_string(),
                pin: PackageSourcePin {
                    registry: pin.file().registry_id().into(),
                    base: *pin.file().canonical_base_fingerprint(),
                    filename: pin.file().filename().into(),
                    size: pin.size(),
                    advertised: matches!(
                        pin.evidence(),
                        crate::packages::python_resolution::lock_model::PinEvidence::Advertised
                    ),
                    build: owner.build_record().cloned(),
                    conda: None,
                },
            });
        }
    }
    let mut distribution_edges = Vec::new();
    let mut pypi_edges = Vec::new();
    for edge in &closed.checked().edges {
        let facts = if let Some(owner) = closed.conda_owner(edge.from) {
            owner.facts()
        } else {
            closed
                .registry_owner(edge.from)
                .context("mixed dependency owner is missing")?
                .facts()
        };
        let declaration = facts
            .requirements()
            .get(edge.declaration)
            .context("mixed dependency declaration is missing")?
            .raw_for_semantic_resolution()
            .to_owned();
        if closed.conda_owner(edge.from).is_none() && closed.conda_owner(edge.to).is_none() {
            pypi_edges.push((
                selected[indices[&edge.from]].name.clone(),
                selected[indices[&edge.to]].name.clone(),
                declaration.clone(),
            ));
        }
        distribution_edges.push(PackageGraphEdge {
            from: indices[&edge.from],
            to: indices[&edge.to],
            declaration,
        });
    }
    let distribution_roots = closed
        .checked()
        .roots
        .iter()
        .map(|root| indices[&root.to])
        .collect::<Vec<_>>();
    let (roots, edges) =
        project_distribution_graph(&mapping, &distribution_roots, &distribution_edges);
    let target = language.shared_target_identity()?;
    for (selected_index, selected) in selected.iter().enumerate() {
        let index = mapping[selected_index];
        if closed.conda_owner(selected.key).is_some() {
            continue;
        }
        let mut reached = BTreeSet::new();
        let mut pending = vec![index];
        while let Some(next) = pending.pop() {
            if reached.insert(next) {
                pending.extend(
                    edges
                        .iter()
                        .filter(|edge| edge.from == next)
                        .map(|edge| edge.to),
                );
            }
        }
        let mut facts = BTreeMap::new();
        for &i in &reached {
            let mut dependencies: Vec<_> = edges
                .iter()
                .filter(|edge| edge.from == i)
                .map(|edge| (nodes[edge.to].name.as_str(), edge.declaration.as_str()))
                .collect();
            dependencies.sort_unstable();
            facts.insert(
                nodes[i].name.as_str(),
                (&nodes[i].version, &nodes[i].source_pin, dependencies),
            );
        }
        let mut hash = Sha256::new();
        hash.update(b"pakro.package-dependency-context/v1\0");
        hash.update(language.key().fingerprint());
        hash.update(serde_json::to_vec(&facts)?);
        let mut built_dependencies = BTreeMap::new();
        for &i in &reached {
            if let Some(build) = &nodes[i].pin.build {
                built_dependencies.insert(nodes[i].name.as_str(), build.fingerprint()?);
            }
        }
        if !built_dependencies.is_empty() {
            hash.update(b"pakro.built-dependency-outputs/v1\0");
            hash.update(serde_json::to_vec(&built_dependencies)?);
        }
        let owner = closed
            .registry_owner(selected.key)
            .context("mixed registry owner is missing")?;
        let source = SourceIdentity::new(
            owner.pin().file().registry_id(),
            *owner.pin().id().as_bytes(),
            IdentityLimits::default(),
        )?;
        nodes[index].instance = PackageInstanceId::python(
            PackageIdentityInput {
                name: &selected.name,
                exact_version: &selected.version,
                source: &source,
                role: PackageRole::Runtime,
                target: &target,
                dependency_context: hash.finalize().into(),
            },
            IdentityLimits::default(),
        )?
        .fingerprint();
    }
    let graph = PackageGraphRecord {
        roots,
        nodes,
        edges,
    };
    let facts: BTreeMap<_, _> = selected
        .iter()
        .enumerate()
        .filter_map(|(selected_index, node)| {
            let index = mapping[selected_index];
            closed.registry_owner(node.key).map(|_| {
                let mut dependencies: Vec<_> = graph
                    .edges
                    .iter()
                    .filter(|edge| edge.from == index)
                    .map(|edge| graph.nodes[edge.to].instance)
                    .collect();
                dependencies.sort_unstable();
                dependencies.dedup();
                (
                    node.key,
                    PackageFacts {
                        key: graph.nodes[index].instance,
                        name: node.name.clone(),
                        version: node.version.clone(),
                        artifact: graph.nodes[index].artifact.clone(),
                        source: graph.nodes[index].source_pin.clone(),
                        dependencies,
                    },
                )
            })
        })
        .collect();
    let external = selected
        .iter()
        .filter_map(|node| closed.conda_owner(node.key))
        .map(|owner| (owner.package().manifest().key(), owner.package().clone()))
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect::<Vec<_>>();
    let (sources, evidence) = closed.into_shared_package_sources()?;
    let mut sources: BTreeMap<CandidateKey, _> = sources.into_iter().collect();
    let batch = facts
        .into_iter()
        .map(|(key, fact)| {
            let source = sources
                .remove(&key)
                .context("mixed wheel source is missing")?;
            Ok((fact, source))
        })
        .collect::<Result<Vec<_>>>()?;
    ensure!(sources.is_empty(), "unexpected mixed registry source");
    evidence.recheck()?;
    let wheels = if batch.is_empty() {
        Vec::new()
    } else {
        crate::libraries::package::layouts::prepare_package_batch(
            context, language, batch, &external,
        )?
    };
    evidence.recheck()?;
    language.check_binding()?;
    Ok(MixedWheels {
        graph,
        wheels,
        evidence,
        pypi_edges,
        builds,
        build_locators,
    })
}

/// Project distribution-level reachability onto actual held package instances.
fn project_distribution_graph(
    mapping: &[usize],
    roots: &[usize],
    edges: &[PackageGraphEdge],
) -> (Vec<usize>, Vec<PackageGraphEdge>) {
    let mut seen_roots = BTreeSet::new();
    let roots = roots
        .iter()
        .map(|index| mapping[*index])
        .filter(|index| seen_roots.insert(*index))
        .collect();
    let mut seen_edges = BTreeSet::new();
    let edges = edges
        .iter()
        .filter_map(|edge| {
            let from = mapping[edge.from];
            let to = mapping[edge.to];
            (from != to && seen_edges.insert((from, to, edge.declaration.clone()))).then(|| {
                PackageGraphEdge {
                    from,
                    to,
                    declaration: edge.declaration.clone(),
                }
            })
        })
        .collect();
    (roots, edges)
}

fn tree_record<'a>(owner: &'a CondaDistribution<'_>) -> &'a rattler_conda_types::RepoDataRecord {
    owner.tree().record()
}

pub(crate) fn validate_held_metadata(
    context: &OperationContext,
    _model: &PythonLockModel,
    language: &LanguageLease,
    layout: &crate::libraries::package::lease::LayoutLease,
    _catalog_graph: Option<&PackageGraphRecord>,
) -> Result<()> {
    context.checkpoint()?;
    ensure!(
        layout.language() == language.key().fingerprint(),
        "mixed layout language differs"
    );
    Ok(())
}

#[cfg(test)]
mod distribution_projection_tests {
    use super::*;
    use pakro_resolver::python_native::SelectedCandidate;

    fn edge(from: usize, to: usize, declaration: &str) -> PackageGraphEdge {
        PackageGraphEdge {
            from,
            to,
            declaration: declaration.into(),
        }
    }

    #[test]
    fn shared_conda_owner_keeps_one_package_instance() {
        let selected = ["alpha", "beta", "consumer"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| SelectedCandidate {
                name: name.into(),
                key: CandidateKey([i as u8; 32]),
                version: "1.0".into(),
                requested_extras: Vec::new(),
            })
            .collect::<Vec<_>>();
        assert_eq!(selected.len(), 3);
        let distribution_edges = vec![
            edge(0, 1, "beta>=1"),
            edge(2, 0, "alpha>=1"),
            edge(2, 1, "beta>=1"),
        ];
        let (roots, edges) =
            project_distribution_graph(&[0, 0, 1], &[0, 1, 2], &distribution_edges);
        assert_eq!(roots, vec![0, 1]);
        assert_eq!(edges, vec![edge(1, 0, "alpha>=1"), edge(1, 0, "beta>=1")]);
    }

    #[test]
    fn distinct_owners_keep_original_graph_order() {
        let input = vec![edge(2, 0, "a"), edge(1, 0, "b")];
        let (roots, edges) = project_distribution_graph(&[0, 1, 2], &[2, 0], &input);
        assert_eq!(roots, vec![2, 0]);
        assert_eq!(edges, input);
    }
}
