//! The mesh view: what this node and its peers report.

use super::*;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NodeInfo {
    pub name: String,
    /// The node's labels (what placement can target).
    #[serde(default)]
    pub labels: Vec<String>,
    /// The old name of `labels`, still sent for peers of older versions.
    #[serde(default)]
    pub groups: Vec<String>,
    /// This node can provision dedicated ephemeral nodes.
    #[serde(default)]
    pub ephemeral_provider: bool,
    /// The rbw version of the vault agent serving this node, when one is attached.
    /// Sessions of this node may use the vault (its setting; off by default on an
    /// ephemeral node).
    #[serde(default = "crate::default_true")]
    pub vault_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_agent: Option<String>,
    /// The host that agent runs on (it can serve several nodes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_host: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ephemeral_nodes: Vec<ephemeral::EphemeralNode>,
    pub url: String,
    pub version: String,
    /// Git commit it was built from (absent in builds without one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    pub uptime_seconds: u64,
    pub active_sessions: usize,
    pub max_sessions: usize,
    pub profiles_count: usize,
    pub recordings_count: usize,
    pub storage_used_bytes: u64,
    pub max_storage_bytes: u64,
    #[serde(default)]
    pub supported_engines: Vec<BrowserEngine>,
    #[serde(default)]
    pub proxies: Vec<proxies::ProxyInfo>,
    /// The SOCKS5 listener it offers its peers (see `egress`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<crate::egress::Advert>,
    #[serde(default)]
    pub settings: settings::NodeSettings,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MeshSession {
    #[serde(flatten)]
    pub session: SessionSummary,
    pub node_name: String,
    pub node_url: String,
    pub is_local: bool,
    /// Its notes: how many, and the latest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<notes::NotesSummary>,
    /// Its public link, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<ShareView>,
    /// Its labels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MeshProfile {
    #[serde(flatten)]
    pub profile: ProfileInfo,
    pub node_name: String,
    pub node_url: String,
    pub is_local: bool,
    /// Its notes: how many, and the latest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<notes::NotesSummary>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MeshTarget {
    #[serde(flatten)]
    pub target: DevToolsTarget,
    pub node_name: String,
    pub node_url: String,
    pub is_local: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MeshRecording {
    #[serde(flatten)]
    pub recording: RecordingMeta,
    pub node_name: String,
    pub node_url: String,
    pub is_local: bool,
    /// Its notes: how many, and the latest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<notes::NotesSummary>,
    /// Its public link, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<ShareView>,
    /// Its labels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MeshOverview {
    pub local_node: NodeInfo,
    pub peers: Vec<PeerState>,
    pub sessions: Vec<MeshSession>,
    pub profiles: Vec<MeshProfile>,
    pub targets: Vec<MeshTarget>,
    pub recordings: Vec<MeshRecording>,
    pub total_sessions: usize,
    pub total_capacity: usize,
    pub total_profiles: usize,
    pub total_recordings: usize,
    pub total_nodes: usize,
    pub online_nodes: usize,
    pub total_storage_bytes: u64,
    pub max_storage_bytes: u64,
    /// The label registry: icons, and what was deleted.
    #[serde(default)]
    pub labels: labels::Digest,
    /// How this node shows agents, for the dashboard, the CLI and the TUI.
    #[serde(default = "looks::Looks::builtin")]
    pub agent_looks: looks::Looks,
}

pub(crate) async fn api_mesh_node(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<serde_json::Value>)> {
    state.check_auth(&headers)?;
    let sessions_count = state.counted_sessions().await;
    let profiles_count = match fs::read_dir(&state.config.profiles_dir).await {
        Ok(mut dir) => {
            let mut c = 0;
            while let Ok(Some(e)) = dir.next_entry().await {
                // Hidden directories (replicas, staging areas) are not profiles: the
                // count must match the listing, or placement sees an incomplete inventory.
                if !e.file_name().to_string_lossy().starts_with('.')
                    && e.file_type().await.map(|t| t.is_dir()).unwrap_or(false)
                {
                    c += 1;
                }
            }
            c
        }
        Err(_) => 0,
    };
    let local_recordings = recorder::list_recordings(&state.recorder_config).await;
    let recordings_count = local_recordings.len();
    let storage_used_bytes: u64 = local_recordings.iter().map(|r| r.size_bytes).sum();
    let max_storage_bytes = state.recorder_config.max_storage_bytes;
    let mut supported_engines = vec![BrowserEngine::Chromium];
    if state.config.firefox_bin.is_some() {
        supported_engines.push(BrowserEngine::Firefox);
    }

    Ok(Json(NodeInfo {
        ephemeral_provider: state.ephemeral_up.is_some() && state.ephemeral_down.is_some(),
        vault_enabled: state.node_vault(),
        vault_host: state
            .passkeys
            .agent_host()
            .filter(|_| state.passkeys.agent_running()),
        vault_agent: state
            .passkeys
            .agent_running()
            .then(|| state.passkeys.agent_rbw().unwrap_or_default()),
        ephemeral_nodes: if query.contains_key("without_ephemeral") {
            Vec::new()
        } else {
            ephemeral::nodes(&state).await
        },
        name: state.node_name.clone(),
        labels: state.effective_groups(),
        groups: state.effective_groups(),
        url: state.public_url.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        revision: REVISION.map(str::to_string),
        uptime_seconds: state.start_time.elapsed().as_secs(),
        active_sessions: sessions_count,
        max_sessions: state.max_sessions,
        profiles_count,
        recordings_count,
        storage_used_bytes,
        max_storage_bytes,
        supported_engines,
        proxies: state.proxy_infos(),
        egress: state.egress.clone(),
        settings: state.settings.get(),
    }))
}

/// How long a peer may take to answer one of the overview's requests.
pub(crate) const PEER_POLL_TIMEOUT: Duration = Duration::from_millis(1800);

/// What one peer reported.
pub(crate) struct PeerReport {
    pub(crate) state: PeerState,
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) sessions: Vec<SessionSummary>,
    pub(crate) profiles: Vec<ProfileInfo>,
    pub(crate) targets: Vec<DevToolsTarget>,
    pub(crate) recordings: Vec<RecordingMeta>,
    pub(crate) shares: Vec<ShareView>,
    pub(crate) notes: HashMap<String, notes::NotesSummary>,
    pub(crate) item_labels: HashMap<String, Vec<String>>,
    pub(crate) max_storage_bytes: u64,
}

/// A GET of the overview's from a peer; None when it cannot be had.
pub(crate) async fn peer_poll<T: serde::de::DeserializeOwned>(
    state: &AppState,
    url: String,
) -> Option<T> {
    state
        .peer_request(state.http_client.get(url))
        .timeout(PEER_POLL_TIMEOUT)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()
}

/// How long a peer's last lists stand in for ones it fails to send.
const PEER_LISTS_KEPT: Duration = Duration::from_secs(30);

/// One list of a peer's as it last sent it, and when.
struct LastGood<T>(Option<(Instant, T)>);

impl<T> Default for LastGood<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Clone + Default> LastGood<T> {
    /// The fresh list, else the last one unless it is too old, else an empty one.
    fn or_last(&mut self, fresh: Option<T>, now: Instant) -> T {
        if let Some(list) = fresh {
            self.0 = Some((now, list.clone()));
            return list;
        }
        self.0
            .take_if(|(at, _)| now.saturating_duration_since(*at) >= PEER_LISTS_KEPT);
        self.0
            .as_ref()
            .map(|(_, list)| list.clone())
            .unwrap_or_default()
    }
}

/// A peer's lists. Not its profiles: placement decides by them, and must see that
/// they are incomplete rather than a copy that may have moved since.
#[derive(Default)]
struct PeerLists {
    sessions: LastGood<Vec<SessionSummary>>,
    targets: LastGood<Vec<DevToolsTarget>>,
    recordings: LastGood<Vec<RecordingMeta>>,
    shares: LastGood<Vec<ShareView>>,
    notes: LastGood<HashMap<String, notes::NotesSummary>>,
    item_labels: LastGood<HashMap<String, Vec<String>>>,
}

/// The peers' last lists, by URL.
#[derive(Default)]
pub struct PeerListCache(std::sync::Mutex<HashMap<String, PeerLists>>);

/// Offers the SOCKS5 listener a peer advertises as a proxy of this node, logged
/// in with the mesh's login (needs the cluster secret, which the peers share).
fn learn_egress(state: &AppState, peer_url: &str, info: &NodeInfo) {
    let proxy = match (&state.cluster_secret, &info.egress) {
        (Some(secret), Some(advert)) if info.name != state.node_name => {
            proxies::mesh_proxy(&info.name, peer_url, advert, &egress::mesh_login(secret))
        }
        _ => None,
    };
    proxies::set_mesh_proxy(peer_url, proxy);
}

/// A peer's node info can take over a second (behind the reverse proxy); this
/// runs in the background, so it may wait.
const MESH_REFRESH_TIMEOUT: Duration = Duration::from_secs(10);

/// Asks every peer for its node info only, so the proxies of the mesh follow it
/// without a dashboard being open. A peer that misses a few polls in a row loses its
/// proxy.
pub(crate) async fn refresh_mesh_proxies(state: &AppState) {
    let peers: Vec<String> = state.peers.read().await.values().cloned().collect();
    proxies::retain_mesh_proxies(&peers);
    futures_util::future::join_all(peers.iter().map(|url| async move {
        let info = async {
            let res = state
                .peer_request(state.http_client.get(format!("{url}/api/mesh/node")))
                .timeout(MESH_REFRESH_TIMEOUT)
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?;
            res.json::<NodeInfo>().await.ok()
        }
        .await;
        match info {
            Some(info) => learn_egress(state, url, &info),
            None => proxies::miss_mesh_proxy(url),
        }
    }))
    .await;
}

pub(crate) async fn fetch_peer(state: &AppState, name: String, url: String) -> PeerReport {
    let unreachable = |latency_ms: Option<u64>, error: String| {
        let mut known = state.peer_lists.0.lock().unwrap();
        let known = known.entry(url.clone()).or_default();
        let now = Instant::now();
        PeerReport {
            state: PeerState {
                ephemeral_provider: false,
                vault_enabled: true,
                vault_agent: None,
                vault_host: None,
                ephemeral_nodes: Vec::new(),
                name: name.clone(),
                labels: Vec::new(),
                groups: Vec::new(),
                url: url.clone(),
                status: "unreachable".to_string(),
                version: None,
                revision: None,
                latency_ms,
                active_sessions: 0,
                max_sessions: 8,
                profiles_count: 0,
                recordings_count: 0,
                storage_used_bytes: 0,
                uptime_seconds: 0,
                supported_engines: vec![BrowserEngine::Chromium],
                proxies: Vec::new(),
                settings: None,
                sessions_stale: true,
                error: Some(error),
            },
            name: name.clone(),
            url: url.clone(),
            sessions: known.sessions.or_last(None, now),
            profiles: Vec::new(),
            targets: known.targets.or_last(None, now),
            recordings: known.recordings.or_last(None, now),
            shares: known.shares.or_last(None, now),
            notes: known.notes.or_last(None, now),
            item_labels: known.item_labels.or_last(None, now),
            max_storage_bytes: 0,
        }
    };

    let t0 = Instant::now();
    let node = state
        .peer_request(state.http_client.get(format!("{url}/api/mesh/node")))
        .timeout(PEER_POLL_TIMEOUT)
        .send()
        .await;
    let latency_ms = t0.elapsed().as_millis() as u64;
    let res = match node {
        Ok(res) if res.status().is_success() => res,
        Ok(res) => return unreachable(Some(latency_ms), format!("HTTP {}", res.status())),
        Err(err) => return unreachable(None, err.to_string()),
    };
    let info: Option<NodeInfo> = res.json().await.ok();
    if let Some(ref info) = info {
        learn_peer_name(state, &name, &url, &info.name).await;
        learn_egress(state, &url, info);
    }

    // The rest at once: a slow peer costs one wait, not four.
    let (sessions, profiles, targets, recordings, shares, notes, label_sync) = tokio::join!(
        peer_poll::<Vec<SessionSummary>>(state, format!("{url}/api/sessions")),
        peer_poll::<Vec<ProfileInfo>>(state, format!("{url}/api/profiles")),
        peer_poll::<Vec<DevToolsTarget>>(state, format!("{url}/json/list")),
        peer_poll::<Vec<RecordingMeta>>(state, format!("{url}/api/recordings")),
        peer_poll::<Vec<ShareView>>(state, format!("{url}/api/shares")),
        peer_poll::<HashMap<String, notes::NotesSummary>>(state, format!("{url}/api/notes")),
        peer_poll::<labels::LabelSync>(state, format!("{url}/api/label-sync")),
    );
    // Registries are compared whenever the overview is: a node that was away catches up.
    if let Some(ref sync) = label_sync {
        labels::reconcile(state, &url, &sync.registry).await;
    }
    let sessions_stale = sessions.is_none();
    let profiles = profiles.unwrap_or_default();
    let (sessions, targets, recordings, shares, notes, item_labels) = {
        let mut known = state.peer_lists.0.lock().unwrap();
        let known = known.entry(url.clone()).or_default();
        let now = Instant::now();
        (
            known.sessions.or_last(sessions, now),
            known.targets.or_last(targets, now),
            known.recordings.or_last(recordings, now),
            known.shares.or_last(shares, now),
            known.notes.or_last(notes, now),
            known.item_labels.or_last(label_sync.map(|s| s.items), now),
        )
    };

    let (peer, name, max_storage_bytes) = match info {
        Some(info) => (
            PeerState {
                ephemeral_provider: info.ephemeral_provider,
                vault_enabled: info.vault_enabled,
                vault_agent: info.vault_agent,
                vault_host: info.vault_host,
                ephemeral_nodes: info.ephemeral_nodes,
                name: info.name.clone(),
                labels: if info.labels.is_empty() {
                    info.groups.clone()
                } else {
                    info.labels.clone()
                },
                groups: if info.labels.is_empty() {
                    info.groups
                } else {
                    info.labels
                },
                url: url.clone(),
                status: "online".to_string(),
                version: Some(info.version),
                revision: info.revision,
                latency_ms: Some(latency_ms),
                active_sessions: info.active_sessions,
                max_sessions: info.max_sessions,
                profiles_count: info.profiles_count,
                recordings_count: info.recordings_count,
                storage_used_bytes: info.storage_used_bytes,
                uptime_seconds: info.uptime_seconds,
                supported_engines: info.supported_engines,
                proxies: info.proxies,
                settings: Some(info.settings),
                sessions_stale,
                error: None,
            },
            info.name,
            info.max_storage_bytes,
        ),
        // Answered, but not as a node: counted online with what is known.
        None => (
            PeerState {
                ephemeral_provider: false,
                vault_enabled: true,
                vault_agent: None,
                vault_host: None,
                ephemeral_nodes: Vec::new(),
                name: name.clone(),
                labels: Vec::new(),
                groups: Vec::new(),
                url: url.clone(),
                status: "online".to_string(),
                version: None,
                revision: None,
                latency_ms: Some(latency_ms),
                active_sessions: 0,
                max_sessions: 8,
                profiles_count: 0,
                recordings_count: 0,
                storage_used_bytes: 0,
                uptime_seconds: 0,
                supported_engines: vec![BrowserEngine::Chromium],
                proxies: Vec::new(),
                settings: None,
                sessions_stale,
                error: None,
            },
            name,
            0,
        ),
    };
    PeerReport {
        state: peer,
        name,
        url,
        sessions,
        profiles,
        targets,
        recordings,
        shares,
        notes,
        item_labels,
        max_storage_bytes,
    }
}

pub async fn fetch_mesh_overview(state: &AppState) -> MeshOverview {
    let peers: Vec<(String, String)> = {
        let guard = state.peers.read().await;
        guard.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    state
        .peer_lists
        .0
        .lock()
        .unwrap()
        .retain(|url, _| peers.iter().any(|(_, u)| u == url));

    // This node and the peers at the same time.
    let local = async {
        let (targets, profiles, recordings, shares, notes, item_labels) = tokio::join!(
            get_local_targets(state),
            get_local_profiles(state),
            recorder::list_recordings(&state.recorder_config),
            state.live_shares(),
            notes::summaries(state),
            labels::items(state),
        );
        // The tab counts come from the target list: no second round of requests.
        let sessions = snapshot_sessions(state).await;
        let active = state.active_recordings.read().await.clone();
        let sessions: Vec<SessionSummary> = sessions
            .iter()
            .map(|s| {
                let tabs = targets
                    .iter()
                    .filter(|t| t.session_id == Some(s.id) && t.target_type == "page")
                    .count();
                s.summary(tabs, active.get(&s.id))
            })
            .collect();
        (
            sessions,
            profiles,
            targets,
            recordings,
            shares,
            notes,
            item_labels,
        )
    };
    let remote = futures_util::future::join_all(
        peers
            .into_iter()
            .map(|(name, url)| fetch_peer(state, name, url)),
    );
    let (
        (
            local_sessions,
            local_profiles,
            local_targets,
            local_recordings,
            local_shares,
            local_notes,
            local_item_labels,
        ),
        reports,
    ) = tokio::join!(local, remote);

    let local_storage_used_bytes: u64 = local_recordings.iter().map(|r| r.size_bytes).sum();
    let mut local_supported_engines = vec![BrowserEngine::Chromium];
    if state.config.firefox_bin.is_some() {
        local_supported_engines.push(BrowserEngine::Firefox);
    }
    let local_node = NodeInfo {
        ephemeral_provider: state.ephemeral_up.is_some() && state.ephemeral_down.is_some(),
        vault_enabled: state.node_vault(),
        vault_host: state
            .passkeys
            .agent_host()
            .filter(|_| state.passkeys.agent_running()),
        vault_agent: state
            .passkeys
            .agent_running()
            .then(|| state.passkeys.agent_rbw().unwrap_or_default()),
        ephemeral_nodes: ephemeral::nodes(state).await,
        name: state.node_name.clone(),
        labels: state.effective_groups(),
        groups: state.effective_groups(),
        url: state.public_url.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        revision: REVISION.map(str::to_string),
        uptime_seconds: state.start_time.elapsed().as_secs(),
        active_sessions: state.counted_sessions().await,
        max_sessions: state.max_sessions,
        profiles_count: local_profiles.len(),
        recordings_count: local_recordings.len(),
        storage_used_bytes: local_storage_used_bytes,
        max_storage_bytes: state.recorder_config.max_storage_bytes,
        supported_engines: local_supported_engines,
        proxies: state.proxy_infos(),
        egress: state.egress.clone(),
        settings: state.settings.get(),
    };

    let mut peer_states = Vec::new();
    let mut all_sessions = Vec::new();
    let mut all_profiles = Vec::new();
    let mut all_targets = Vec::new();
    let mut all_recordings = Vec::new();

    let (node_name, node_url) = (local_node.name.clone(), local_node.url.clone());
    all_sessions.extend(local_sessions.into_iter().map(|session| {
        MeshSession {
            notes: local_notes.get(&format!("session/{}", session.id)).cloned(),
            labels: local_item_labels
                .get(&format!("session/{}", session.id))
                .cloned()
                .unwrap_or_default(),
            share: share_of(&local_shares, ShareKind::Session, session.id),
            session,
            node_name: node_name.clone(),
            node_url: node_url.clone(),
            is_local: true,
        }
    }));
    all_profiles.extend(local_profiles.into_iter().map(|profile| MeshProfile {
        notes: profile_notes(&local_notes, &profile),
        profile,
        node_name: node_name.clone(),
        node_url: node_url.clone(),
        is_local: true,
    }));
    all_targets.extend(local_targets.into_iter().map(|target| MeshTarget {
        target,
        node_name: node_name.clone(),
        node_url: node_url.clone(),
        is_local: true,
    }));
    all_recordings.extend(local_recordings.into_iter().map(|recording| {
        MeshRecording {
            notes: local_notes
                .get(&format!("recording/{}", recording.id))
                .cloned(),
            labels: local_item_labels
                .get(&format!("recording/{}", recording.id))
                .cloned()
                .unwrap_or_default(),
            share: share_of(&local_shares, ShareKind::Recording, recording.id),
            recording,
            node_name: node_name.clone(),
            node_url: node_url.clone(),
            is_local: true,
        }
    }));

    let mut total_capacity = local_node.max_sessions;
    let mut online_nodes = 1;
    let mut total_storage_bytes = local_node.storage_used_bytes;
    let mut max_storage_bytes = local_node.max_storage_bytes;

    for report in reports {
        if report.state.status == "online" {
            online_nodes += 1;
            total_capacity += report.state.max_sessions;
            total_storage_bytes += report.state.storage_used_bytes;
            max_storage_bytes += report.max_storage_bytes;
        }
        peer_states.push(report.state);
        let (node_name, node_url) = (report.name, report.url);
        let (shares, notes, item_labels) = (report.shares, report.notes, report.item_labels);
        all_sessions.extend(report.sessions.into_iter().map(|session| {
            MeshSession {
                notes: notes.get(&format!("session/{}", session.id)).cloned(),
                labels: item_labels
                    .get(&format!("session/{}", session.id))
                    .cloned()
                    .unwrap_or_default(),
                share: share_of(&shares, ShareKind::Session, session.id),
                session,
                node_name: node_name.clone(),
                node_url: node_url.clone(),
                is_local: false,
            }
        }));
        all_profiles.extend(report.profiles.into_iter().map(|profile| MeshProfile {
            notes: profile_notes(&notes, &profile),
            profile,
            node_name: node_name.clone(),
            node_url: node_url.clone(),
            is_local: false,
        }));
        all_targets.extend(report.targets.into_iter().map(|target| MeshTarget {
            target,
            node_name: node_name.clone(),
            node_url: node_url.clone(),
            is_local: false,
        }));
        all_recordings.extend(report.recordings.into_iter().map(|recording| {
            MeshRecording {
                notes: notes.get(&format!("recording/{}", recording.id)).cloned(),
                labels: item_labels
                    .get(&format!("recording/{}", recording.id))
                    .cloned()
                    .unwrap_or_default(),
                share: share_of(&shares, ShareKind::Recording, recording.id),
                recording,
                node_name: node_name.clone(),
                node_url: node_url.clone(),
                is_local: false,
            }
        }));
    }

    all_recordings.sort_by_key(|r| std::cmp::Reverse(r.recording.started_at_secs));

    let total_nodes = 1 + peer_states.len();
    let total_sessions = all_sessions.len();
    let total_profiles = all_profiles.len();
    let total_recordings = all_recordings.len();

    let overview = MeshOverview {
        local_node,
        peers: peer_states,
        sessions: all_sessions,
        profiles: all_profiles,
        targets: all_targets,
        recordings: all_recordings,
        total_sessions,
        total_capacity,
        total_profiles,
        total_recordings,
        total_nodes,
        online_nodes,
        total_storage_bytes,
        max_storage_bytes,
        labels: labels::digest(state).await,
        agent_looks: looks::current(),
    };
    state.peer_memory.learn(&overview).await;
    overview
}

/// A profile's notes among a node's (they are keyed by its id).
fn profile_notes(
    notes: &HashMap<String, notes::NotesSummary>,
    profile: &ProfileInfo,
) -> Option<notes::NotesSummary> {
    notes.get(&format!("profile/{}", profile.id?)).cloned()
}

/// The public link of a session or recording among a node's shares.
fn share_of(shares: &[ShareView], kind: ShareKind, target: Uuid) -> Option<ShareView> {
    shares
        .iter()
        .find(|s| s.share.kind == kind && s.share.target == target)
        .cloned()
}

pub(crate) async fn api_mesh_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, (StatusCode, Json<serde_json::Value>)> {
    state.check_auth(&headers)?;
    let snapshot = state.overview_snapshot(Duration::from_millis(750)).await;
    Ok((
        [(header::CONTENT_TYPE, "application/json")],
        snapshot.json.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_poll_keeps_the_last_list_for_a_while() {
        let mut list = LastGood::<Vec<u8>>::default();
        let t0 = Instant::now();
        assert!(list.or_last(None, t0).is_empty(), "nothing known yet");
        assert_eq!(list.or_last(Some(vec![1, 2]), t0), [1, 2]);
        let soon = t0 + PEER_LISTS_KEPT / 2;
        assert_eq!(list.or_last(None, soon), [1, 2]);
        // Failures do not extend it.
        assert!(list.or_last(None, t0 + PEER_LISTS_KEPT).is_empty());
        assert!(list.or_last(None, soon).is_empty(), "dropped for good");
    }

    #[test]
    fn an_answer_always_replaces_the_last_list() {
        let mut list = LastGood::default();
        let t0 = Instant::now();
        list.or_last(Some(vec![1, 2]), t0);
        assert!(list.or_last(Some(vec![]), t0).is_empty(), "really stopped");
        assert!(list.or_last(None, t0).is_empty());
    }

    #[test]
    fn a_hung_browser_fits_into_a_peers_poll() {
        assert!(TAB_QUERY_TIMEOUT + Duration::from_millis(500) <= PEER_POLL_TIMEOUT);
    }
}
