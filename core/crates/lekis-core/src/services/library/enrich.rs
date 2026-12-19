//! 元数据补全、封面与歌词领域服务。

use super::LibraryService;
use crate::{
    artwork_local, connect, enrich,
    enrich::{ArtworkSearchResult, EnrichReport, EnrichSkip},
    enrich_providers::{
        self, builtin_provider_credential_ref, EnrichProviderInfo, EnrichProviderTestResult,
    },
    lyrics_local,
    runtime::{op_json, Services},
    search_apple_albums_with_token, sidecars, sync_engine, LekisCore,
};
use lekis_enrich::custom_api::CustomEnrichApiConfig;
use lekis_library::{EnrichCandidateRow, LyricsRow};
use lekis_types::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 一次换封面的结果：新封面，以及换之前的状态（撤销用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtworkChange {
    /// 新封面。
    pub artwork_id: ArtworkId,
    /// 每首曲目原来自己钉的封面。
    pub previous_tracks: Vec<(TrackId, Option<ArtworkId>)>,
    /// 专辑原来的封面。
    pub previous_album: Option<(AlbumId, Option<ArtworkId>)>,
}

/// 用户选的封面图片不能为空，也不能大得离谱（解码会吃光内存）。
fn check_artwork_image(image: &[u8]) -> Result<()> {
    const MAX_IMAGE: usize = 40 * 1024 * 1024;
    if image.is_empty() || image.len() > MAX_IMAGE {
        return Err(LekisError::invalid("封面图片为空或超过 40 MB"));
    }
    Ok(())
}

/// Online lookup is scoped to this core/library; errors remain visible to callers.
async fn lookup_online_lyrics(
    s: &Arc<Services>,
    id: TrackId,
    force: bool,
) -> Result<Option<Lyrics>> {
    s.lyrics_lookup
        .lookup(id, force, || async {
            if !force {
                if let Some(found) = s.library.active_lyrics(id).await? {
                    return Ok(Some(found));
                }
            }
            let server_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            for file in s.library.track_files(id).await? {
                if !matches!(file.source_kind, SourceKind::Jellyfin | SourceKind::OpenSubsonic | SourceKind::Plex) { continue; }
                if tokio::time::Instant::now() >= server_deadline { break; }
                let Some(external_id) = file.external_id.as_deref() else { continue; };
                match s.resolver.server_for(file.source_id).await {
                    Ok(server) => match tokio::time::timeout_at(
                        server_deadline, server.lyrics(external_id)
                    ).await {
                        Ok(Ok(Some(lyrics))) => {
                            let versions = s.library.list_lyrics(id).await?;
                            let exists = versions.iter().any(|row| row.lyrics.source == lyrics.source
                                && row.lyrics.format == lyrics.format && row.lyrics.content == lyrics.content);
                            if !exists {
                                if force && s.library.active_lyrics(id).await?.is_some() {
                                    s.library.save_lyrics_inactive(id, lyrics).await?;
                                } else {
                                    s.library.save_lyrics(id, lyrics).await?;
                                }
                            }
                            return s.library.active_lyrics(id).await;
                        }
                        Ok(Ok(None)) => {},
                        Ok(Err(e)) => tracing::debug!(target: "core", code = %e.code.as_str(), "server lyrics lookup failed"),
                        Err(_) => tracing::debug!(target: "core", "server lyrics lookup timed out"),
                    },
                    Err(e) => tracing::debug!(target: "core", code = %e.code.as_str(), "server lyrics client unavailable"),
                }
            }
            if let Err(error) = s.enrich.fetch_plugin_lyrics(&s.library, &s.plugins, id).await {
                tracing::debug!(target: "core", code = %error.code.as_str(), "plugin lyrics lookup unavailable");
            }
            if !force {
                if let Some(active) = s.library.active_lyrics(id).await? {
                    let _ = sidecars::persist_for_track(s, id, false).await;
                    return Ok(Some(active));
                }
            }
            let found = tokio::time::timeout(
                std::time::Duration::from_secs(25),
                s.enrich.fetch_lyrics(&s.library, id, force),
            )
            .await
            .map_err(|_| LekisError::new(ErrorCode::Network, "lyrics lookup timed out"))??;
            if found {
                let active = s.library.active_lyrics(id).await?;
                if active.is_some() {
                    let _ = sidecars::persist_for_track(s, id, false).await;
                }
                Ok(active)
            } else {
                Ok(None)
            }
        })
        .await
}

/// 清掉被旧版有损解码写坏的侧车歌词缓存，再用当前解码器重读同名侧车。
/// 只在内容确实含 U+FFFD 时调用；读不到/仍然乱码时返回 None，调用方保留原值。
async fn repair_mojibake_sidecar(s: &Arc<Services>, id: TrackId) -> Result<Option<Lyrics>> {
    let _ = s.library.clear_lyrics(id).await?;
    let found = lyrics_local::find_and_store(s, id).await?;
    Ok(found.filter(|lyrics| !lyrics.content.contains('\u{fffd}')))
}

/// 先尝试从本地/NAS 目录侧车复用已存在的歌词和封面，再决定是否联网查询，
/// 并在查询结束后写回侧车文件与 `.lekis-meta.json` 负缓存标记。
async fn enrich_one_with_sidecars(
    s: &Arc<Services>,
    id: TrackId,
    extra_skip: EnrichSkip,
) -> Result<EnrichReport> {
    let scope = s
        .library
        .get_setting("enrich.scope")
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| "all".to_string());
    let want_lyrics = scope != "artwork" && !extra_skip.skip_lyrics;
    let want_artwork = scope != "lyrics" && !extra_skip.skip_artwork;

    let mut report = EnrichReport::default();

    if want_lyrics && s.library.active_lyrics(id).await?.is_none() {
        match lyrics_local::find_and_store_for_enrich(s, id).await {
            Ok(Some(_)) => report.auto_applied += 1,
            Ok(None) => {}
            Err(error) => tracing::debug!(
                target: "lekis_core::enrich",
                code = %error.code.as_str(),
                "sidecar lyrics reuse failed before online enrich"
            ),
        }
    }
    if want_artwork && s.library.effective_artwork_id(id).await?.is_none() {
        match artwork_local::find_and_store_for_track(s, id).await {
            Ok(true) => report.auto_applied += 1,
            Ok(false) => {}
            Err(error) => tracing::debug!(
                target: "lekis_core::enrich",
                code = %error.code.as_str(),
                "sidecar artwork reuse failed before online enrich"
            ),
        }
    }

    let need_online_lyrics = want_lyrics && s.library.active_lyrics(id).await?.is_none();
    let need_online_artwork = want_artwork && s.library.effective_artwork_id(id).await?.is_none();
    if !need_online_lyrics && !need_online_artwork {
        return Ok(report);
    }

    let (miss_lyrics, miss_artwork) = sidecars::recent_enrich_misses(s, id).await;
    let skip = EnrichSkip {
        skip_lyrics: extra_skip.skip_lyrics || miss_lyrics,
        skip_artwork: extra_skip.skip_artwork || miss_artwork,
    };
    let (online, misses) = s
        .enrich
        .enrich_track_with_skip(&s.library, id, skip)
        .await?;
    report.auto_applied += online.auto_applied;
    report.queued += online.queued;
    report.discarded += online.discarded;

    if let Err(error) = sidecars::persist_for_track(s, id, false).await {
        tracing::debug!(
            target: "lekis_core::enrich",
            code = %error.code.as_str(),
            "persisting sidecars failed"
        );
    }
    if misses.lyrics_missed || misses.artwork_missed {
        if let Err(error) =
            sidecars::record_enrich_miss(s, id, misses.lyrics_missed, misses.artwork_missed).await
        {
            tracing::debug!(
                target: "lekis_core::enrich",
                code = %error.code.as_str(),
                "persisting enrich miss marker failed"
            );
        }
    }
    Ok(report)
}

impl LibraryService {
    /// Search Spotify albums with a short-lived user-supplied access token saved
    /// through `set_credential` under `lekis.spotify.access_token`. Results are
    /// transient: display them with Spotify branding and their `spotify_url`.
    pub async fn search_spotify_albums(
        &self,
        album: String,
        artist: String,
        market: String,
    ) -> Result<Vec<lekis_enrich::spotify::SpotifyAlbum>> {
        let services = self.services.clone();
        self.run(async move {
            let token = services
                .platform
                .credentials
                .get("lekis.spotify.access_token")
                .ok_or_else(|| {
                    LekisError::new(ErrorCode::Auth, "Spotify access token is not configured")
                })?;
            lekis_enrich::spotify::SpotifyCatalog::new()?
                .search_albums(&token, &album, &artist, &market)
                .await
        })
        .await
    }

    /// Search Apple Music using the encrypted platform credential store.
    pub async fn search_apple_albums(
        &self,
        album: String,
        artist: String,
        market: String,
    ) -> Result<Vec<lekis_enrich::apple_music::AppleAlbum>> {
        let services = self.services.clone();
        self.run(async move {
            let token = services
                .platform
                .credentials
                .get("lekis.apple_music.developer_token")
                .ok_or_else(|| {
                    LekisError::new(
                        ErrorCode::Auth,
                        "Apple Music developer token is not configured",
                    )
                })?;
            search_apple_albums_with_token(token, album, artist, market).await
        })
        .await
    }

    /// 对单曲跑一次补全（歌词 + 封面）。
    ///
    /// 先复用同目录已有侧车（`cover.jpg` / 同名 `.lrc`）与 `.lekis-meta.json` 近期无匹配标记；
    /// 仍缺失时再联网查询：分数 ≥ 0.85 的直接应用并写回侧车，0.5~0.85 进待确认队列，< 0.5 丢弃。
    pub async fn enrich_track(&self, id: TrackId) -> Result<EnrichReport> {
        let s = self.services.clone();
        let report = self
            .run(async move { enrich_one_with_sidecars(&s, id, EnrichSkip::default()).await })
            .await?;
        if report.queued > 0 {
            let s2 = self.services.clone();
            let pending = self
                .run(async move { s2.library.pending_candidate_count().await })
                .await? as u32;
            self.services
                .events
                .emit(CoreEvent::EnrichQueueChanged { pending });
        }
        self.services.events.emit(CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog,
        });
        Ok(report)
    }

    /// 取消正在运行的批量元数据补全。
    pub fn cancel_enrich_batch(&self) {
        self.services.enrich_cancel.store(true, Ordering::SeqCst);
    }

    /// 后台并发补全一批曲目（Jellyfin 专辑优先思路）：
    /// - 封面维度按 `album_id` 去重，每张专辑只由 1 首代表曲查封面并挂到 `album.artwork_id`；
    /// - 并发执行（4 路流水线重叠不同提供方与封面下载），实时节流推送 `EnrichProgress` 与 `LibraryChanged`；
    /// - 支持随时调用 [`Self::cancel_enrich_batch`] 中止。
    pub async fn enrich_tracks(&self, ids: Vec<TrackId>) -> Result<EnrichReport> {
        use futures_util::{stream, StreamExt};

        self.services.enrich_cancel.store(false, Ordering::SeqCst);
        let s = self.services.clone();
        let report = self
            .run(async move {
                let scope = s
                    .library
                    .get_setting("enrich.scope")
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "all".to_string());

                // 阶段规划：先拆出每张专辑的封面代表曲（phase1），再处理同专辑其余曲目的歌词（phase2）。
                let mut seen_albums: HashSet<AlbumId> = HashSet::new();
                let mut seen_tracks: HashSet<TrackId> = HashSet::new();
                let mut phase1: Vec<(TrackId, String, EnrichSkip)> = Vec::new();
                let mut phase2: Vec<(TrackId, String, EnrichSkip)> = Vec::new();

                for id in ids {
                    if !seen_tracks.insert(id) {
                        continue;
                    }
                    let (album_id, title) = match s.library.get_track(id).await {
                        Ok(t) => (t.album_id, t.title),
                        Err(_) => (None, String::new()),
                    };
                    if scope == "lyrics" {
                        phase1.push((
                            id,
                            title,
                            EnrichSkip {
                                skip_lyrics: false,
                                skip_artwork: true,
                            },
                        ));
                    } else if let Some(aid) = album_id {
                        if seen_albums.insert(aid) {
                            phase1.push((id, title, EnrichSkip::default()));
                        } else if scope != "artwork" {
                            // 同专辑后续曲目不再重复拉封面，仅补歌词。
                            phase2.push((
                                id,
                                title,
                                EnrichSkip {
                                    skip_lyrics: false,
                                    skip_artwork: true,
                                },
                            ));
                        }
                    } else {
                        phase1.push((id, title, EnrichSkip::default()));
                    }
                }

                let total_count = (phase1.len() + phase2.len()) as u32;
                if total_count == 0 {
                    return Ok(EnrichReport::default());
                }

                let completed = Arc::new(AtomicU32::new(0));
                let auto_applied = Arc::new(AtomicU32::new(0));
                let queued = Arc::new(AtomicU32::new(0));
                let discarded = Arc::new(AtomicU32::new(0));
                let last_catalog_emit = Arc::new(std::sync::Mutex::new(
                    Instant::now() - Duration::from_secs(10),
                ));

                s.events.emit(CoreEvent::EnrichProgress {
                    completed: 0,
                    total: total_count,
                    auto_applied: 0,
                    queued: 0,
                    current_title: phase1
                        .first()
                        .map(|(_, t, _)| t.clone())
                        .filter(|t| !t.is_empty()),
                    done: false,
                    cancelled: false,
                });

                for batch in [phase1, phase2] {
                    if batch.is_empty() || s.enrich_cancel.load(Ordering::SeqCst) {
                        continue;
                    }
                    let s_ref = &s;
                    let completed_ref = &completed;
                    let auto_ref = &auto_applied;
                    let queued_ref = &queued;
                    let discarded_ref = &discarded;
                    let emit_ref = &last_catalog_emit;

                    stream::iter(batch)
                        .map(|(id, title, skip)| async move {
                            if s_ref.enrich_cancel.load(Ordering::SeqCst) {
                                return;
                            }
                            match enrich_one_with_sidecars(s_ref, id, skip).await {
                                Ok(r) => {
                                    auto_ref.fetch_add(r.auto_applied, Ordering::Relaxed);
                                    queued_ref.fetch_add(r.queued, Ordering::Relaxed);
                                    discarded_ref.fetch_add(r.discarded, Ordering::Relaxed);
                                    if r.auto_applied > 0 {
                                        let should_emit = emit_ref
                                            .lock()
                                            .map(|mut last| {
                                                if last.elapsed() >= Duration::from_millis(1500) {
                                                    *last = Instant::now();
                                                    true
                                                } else {
                                                    false
                                                }
                                            })
                                            .unwrap_or(false);
                                        if should_emit {
                                            s_ref.events.emit(CoreEvent::LibraryChanged {
                                                scope: LibraryScope::Catalog,
                                            });
                                        }
                                    }
                                }
                                Err(e) => tracing::warn!(
                                    target: "lekis_core::enrich",
                                    code = %e.code.as_str(),
                                    "补全单曲失败，继续下一首"
                                ),
                            }
                            let done_now = completed_ref.fetch_add(1, Ordering::Relaxed) + 1;
                            s_ref.events.emit(CoreEvent::EnrichProgress {
                                completed: done_now,
                                total: total_count,
                                auto_applied: auto_ref.load(Ordering::Relaxed),
                                queued: queued_ref.load(Ordering::Relaxed),
                                current_title: (!title.is_empty()).then_some(title),
                                done: false,
                                cancelled: false,
                            });
                        })
                        .buffer_unordered(4)
                        .collect::<Vec<()>>()
                        .await;
                }

                let was_cancelled = s.enrich_cancel.load(Ordering::SeqCst);
                let final_report = EnrichReport {
                    auto_applied: auto_applied.load(Ordering::Relaxed),
                    queued: queued.load(Ordering::Relaxed),
                    discarded: discarded.load(Ordering::Relaxed),
                };
                s.events.emit(CoreEvent::EnrichProgress {
                    completed: completed.load(Ordering::Relaxed),
                    total: total_count,
                    auto_applied: final_report.auto_applied,
                    queued: final_report.queued,
                    current_title: None,
                    done: true,
                    cancelled: was_cancelled,
                });
                Ok(final_report)
            })
            .await?;
        let s2 = self.services.clone();
        let pending = self
            .run(async move { s2.library.pending_candidate_count().await })
            .await? as u32;
        self.services
            .events
            .emit(CoreEvent::EnrichQueueChanged { pending });
        self.services.events.emit(CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog,
        });
        Ok(report)
    }

    /// 列出全部内置 + 自定义元数据提供方状态（开关、优先级、API Key 与熔断状态）。
    pub async fn enrich_providers_status(&self) -> Result<Vec<EnrichProviderInfo>> {
        let s = self.services.clone();
        self.run(async move { Ok(s.enrich.providers_status(&s.library).await) })
            .await
    }

    /// 保存内置/自定义提供方的启停列表与顺序（`kind`: `"artwork"` 或 `"lyrics"`）。
    pub async fn save_enrich_provider_prefs(
        &self,
        kind: String,
        disabled_ids: Vec<String>,
        order_ids: Vec<String>,
    ) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            enrich_providers::save_provider_prefs(&s.library, &kind, disabled_ids, order_ids).await
        })
        .await
    }

    /// 为内置需 Key 提供方保存加密 API Key / Token（写入系统钥匙串，不落明文）。
    pub async fn save_enrich_provider_key(
        &self,
        provider_id: String,
        secret: String,
    ) -> Result<()> {
        let cred_ref = builtin_provider_credential_ref(provider_id.trim())
            .ok_or_else(|| LekisError::invalid("该内置提供方不支持配置 API Key"))?;
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return Err(LekisError::invalid("API Key 不能为空"));
        }
        self.services.platform.credentials.set(cred_ref, trimmed)?;
        self.services.enrich.reset_circuit_breakers();
        Ok(())
    }

    /// 清除内置需 Key 提供方的加密 API Key / Token。
    pub async fn delete_enrich_provider_key(&self, provider_id: String) -> Result<()> {
        let cred_ref = builtin_provider_credential_ref(provider_id.trim())
            .ok_or_else(|| LekisError::invalid("该内置提供方不支持配置 API Key"))?;
        self.services.platform.credentials.delete(cred_ref)?;
        Ok(())
    }

    /// 列出用户自定义 HTTP API 元数据提供方配置（不含明文密钥）。
    pub async fn list_custom_enrich_apis(&self) -> Result<Vec<CustomEnrichApiConfig>> {
        let s = self.services.clone();
        self.run(async move { Ok(enrich_providers::load_custom_apis(&s.library).await) })
            .await
    }

    /// 新增或更新一条用户自定义 HTTP API 封面/歌词源（可选加密密钥写入系统钥匙串）。
    pub async fn upsert_custom_enrich_api(
        &self,
        cfg: CustomEnrichApiConfig,
        secret: Option<String>,
    ) -> Result<CustomEnrichApiConfig> {
        let s = self.services.clone();
        self.run(async move {
            let saved = enrich_providers::upsert_custom_api(
                &s.library,
                s.platform.credentials.as_ref(),
                cfg,
                secret,
            )
            .await?;
            s.enrich.reset_circuit_breakers();
            Ok(saved)
        })
        .await
    }

    /// 删除一条用户自定义 HTTP API 及其加密密钥。
    pub async fn delete_custom_enrich_api(&self, id: String) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            enrich_providers::delete_custom_api(&s.library, s.platform.credentials.as_ref(), &id)
                .await
        })
        .await
    }

    /// 现场测试指定封面或歌词提供方（内置或自定义），返回耗时与命中预览。
    pub async fn test_enrich_provider(
        &self,
        provider_id: String,
        kind: String,
        title: String,
        artist: String,
        album: Option<String>,
    ) -> Result<EnrichProviderTestResult> {
        let s = self.services.clone();
        self.run(async move {
            s.enrich
                .test_provider(&s.library, &provider_id, &kind, title, artist, album)
                .await
        })
        .await
    }

    /// 手动重置全部元数据提供方的熔断器状态。
    pub fn reset_enrich_circuit_breakers(&self) {
        self.services.enrich.reset_circuit_breakers();
    }

    /// 待确认队列里的一页候选（拉取前先自动清理已有封面的过期封面候选）。
    pub async fn pending_candidates(&self, limit: u32) -> Result<Vec<EnrichCandidateRow>> {
        let s = self.services.clone();
        self.run(async move {
            let _ = s.library.dismiss_stale_artwork_candidates().await;
            s.library.list_pending_candidates(limit).await
        })
        .await
    }

    /// 待确认候选总数（"待确认 (N)" 角标用）。
    pub async fn pending_candidate_count(&self) -> Result<u64> {
        let s = self.services.clone();
        self.run(async move {
            let _ = s.library.dismiss_stale_artwork_candidates().await;
            s.library.pending_candidate_count().await
        })
        .await
    }

    /// 接受一条候选：把内容真正写进库（歌词 / 覆盖层），再改状态。
    pub async fn accept_candidate(&self, id: i64) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            let pending = s
                .library
                .list_pending_candidates(TrackQuery::MAX_LIMIT)
                .await?;
            let row = pending
                .into_iter()
                .find(|r| r.id == id)
                .ok_or_else(|| LekisError::not_found(format!("enrich candidate {id}")))?;
            s.enrich.apply_candidate(&s.library, &row).await?;
            // 封面类候选在 apply_candidate 落盘后已被 dismiss_stale_artwork_candidates 清理，
            // 不再是 pending 状态；这里只把仍处于 pending 的候选标记为 accepted。
            if let Err(e) = s.library.accept_candidate(id).await {
                if e.code != ErrorCode::NotFound {
                    return Err(e);
                }
            }
            if let Err(error) = sidecars::persist_for_candidate(&s, &row).await {
                tracing::debug!(
                    target: "lekis_core::enrich",
                    code = %error.code.as_str(),
                    "persisting accepted candidate sidecars failed"
                );
            }
            let pending = s.library.pending_candidate_count().await? as u32;
            s.events.emit(CoreEvent::EnrichQueueChanged { pending });
            s.events.emit(CoreEvent::LibraryChanged {
                scope: LibraryScope::Catalog,
            });
            Ok(())
        })
        .await
    }

    /// 拒绝一条候选。
    pub async fn reject_candidate(&self, id: i64) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            s.library.reject_candidate(id).await?;
            let pending = s.library.pending_candidate_count().await? as u32;
            s.events.emit(CoreEvent::EnrichQueueChanged { pending });
            Ok(())
        })
        .await
    }

    /// 全部接受。
    pub async fn accept_all_candidates(&self) -> Result<u64> {
        let s = self.services.clone();
        let n = self
            .run(async move {
                // 逐条应用内容再改状态，否则 accepted 了但数据没写进去。
                let pending = s
                    .library
                    .list_pending_candidates(TrackQuery::MAX_LIMIT)
                    .await?;
                let mut applied = 0u64;
                for row in &pending {
                    if s.enrich.apply_candidate(&s.library, row).await.is_ok() {
                        s.library.accept_candidate(row.id).await?;
                        if let Err(error) = sidecars::persist_for_candidate(&s, row).await {
                            tracing::debug!(
                                target: "lekis_core::enrich",
                                code = %error.code.as_str(),
                                "persisting accepted candidate sidecars failed"
                            );
                        }
                        applied += 1;
                    }
                }
                Ok(applied)
            })
            .await?;
        self.services
            .events
            .emit(CoreEvent::EnrichQueueChanged { pending: 0 });
        self.services.events.emit(CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog,
        });
        Ok(n)
    }

    /// 当前生效的歌词（ENR-03）。
    ///
    /// 电台没有歌词：直接返回 `None`，不查库、不发网络请求。
    pub async fn lyrics(&self, id: TrackId) -> Result<Option<Lyrics>> {
        if id.0 < 0 {
            return Ok(None);
        }
        let s = self.services.clone();
        self.run(async move {
            if let Some(found) = s.library.active_lyrics(id).await? {
                // 旧版把 GBK/Big5 侧车按 UTF-8 有损解码后写进了缓存（粤语/繁体老 LRC
                // 最常见）。遇到替换字符时清掉这份坏缓存并用修复后的解码重读侧车，
                // 让升级前的历史乱码自动自愈，不需要用户手动清库或重新扫描。
                if found.source == "sidecar" && found.content.contains('\u{fffd}') {
                    if let Ok(Some(fixed)) = repair_mojibake_sidecar(&s, id).await {
                        return Ok(Some(fixed));
                    }
                }
                return Ok(Some(found));
            }
            // 本地：同名 .lrc / 内嵌歌词标签。
            match lyrics_local::find_and_store(&s, id).await {
                Ok(Some(found)) => return Ok(Some(found)),
                Ok(None) => {}
                Err(e) => tracing::debug!(target: "core", code = %e.code.as_str(), "local lyrics lookup failed"),
            }
            lookup_online_lyrics(&s, id, false).await
        })
            .await
    }

    /// 显式重试在线歌词查找，绕过短期失败缓存；保留当前已选择的版本。
    pub async fn retry_lyrics(&self, id: TrackId) -> Result<Option<Lyrics>> {
        if id.0 < 0 {
            return Ok(None);
        }
        let s = self.services.clone();
        self.run(async move { lookup_online_lyrics(&s, id, true).await })
            .await
    }

    /// 将已存储的版本设为当前歌词（验证该版本确实属于此曲目）。
    pub async fn activate_lyrics(&self, id: TrackId, lyrics_id: i64) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            s.library.activate_lyrics(id, lyrics_id).await?;
            if let Err(error) = sidecars::persist_for_track(&s, id, true).await {
                tracing::debug!(
                    target: "core::sidecars",
                    code = %error.code.as_str(),
                    "persisting activated lyrics sidecar failed"
                );
            }
            Ok(())
        })
        .await?;
        self.services.events.emit(CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog,
        });
        Ok(())
    }

    /// 这首歌所有可用歌词（按来源优先级排序，供用户切换）。
    pub async fn lyrics_versions(&self, id: TrackId) -> Result<Vec<LyricsRow>> {
        if id.0 < 0 {
            return Ok(Vec::new());
        }
        let s = self.services.clone();
        self.run(async move { s.library.list_lyrics(id).await })
            .await
    }

    /// Read local lyric versions with recording details for manual selection.
    pub async fn stored_lyric_versions(
        &self,
        id: TrackId,
    ) -> Result<Vec<lekis_library::LyricSearchVersion>> {
        let s = self.services.clone();
        self.run(async move { s.library.stored_lyric_versions(id).await })
            .await
    }

    /// Search edited tags without changing track metadata or its selected lyrics.
    pub async fn search_lyric_versions(
        &self,
        id: TrackId,
        title: String,
        artist: String,
    ) -> Result<Vec<lekis_library::LyricSearchVersion>> {
        let s = self.services.clone();
        self.run(async move {
            s.enrich
                .manual_lyric_search(&s.library, id, title, artist)
                .await
        })
        .await
    }

    /// 手动导入 / 粘贴歌词（ENR-07）。
    pub async fn set_lyrics(&self, id: TrackId, lyrics: Lyrics) -> Result<i64> {
        let s = self.services.clone();
        let created = self
            .run(async move {
                let created = s.library.save_selected_lyrics(id, lyrics).await?;
                if let Err(error) = sidecars::persist_for_track(&s, id, true).await {
                    tracing::debug!(
                        target: "core::sidecars",
                        code = %error.code.as_str(),
                        "persisting edited lyrics sidecar failed"
                    );
                }
                Ok(created)
            })
            .await?;
        self.services.events.emit(CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog,
        });
        Ok(created)
    }

    /// 调整歌词整体偏移（ENR-07），并同步到目录 `.lekis-meta.json`。
    pub async fn set_lyrics_offset(&self, id: TrackId, offset_ms: i32) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            s.library.set_lyrics_offset(id, offset_ms).await?;
            if let Ok(track) = s.library.get_track(id).await {
                let op = sync_engine::track_overlay_op(
                    &s.clock,
                    &track.uid.0,
                    "lyrics_offset_ms",
                    Some(serde_json::json!(i64::from(offset_ms))),
                );
                let _ = s
                    .library
                    .enqueue_sync_op(op.hlc.to_string(), op_json(&op)?)
                    .await;
            }
            if let Err(error) = sidecars::persist_metadata_for_track(&s, id).await {
                tracing::debug!(
                    target: "core::sidecars",
                    code = %error.code.as_str(),
                    "persisting lyrics offset sidecar failed"
                );
            }
            Ok(())
        })
        .await
    }

    /// 曲目的生效封面（曲目级优先，回落专辑级）。电台没有本地封面。
    pub async fn artwork(&self, id: TrackId) -> Result<Option<lekis_library::ArtworkRow>> {
        if ConnectMediaId::from_track_id(id).is_some() {
            let s = self.services.clone();
            return self
                .run(async move { connect::media::remote_artwork(&s, id).await })
                .await;
        }
        if id.0 < 0 {
            return Ok(None);
        }
        let s = self.services.clone();
        self.run(async move { Ok(s.plugins.artwork_for_track(id, false).await) })
            .await
    }

    /// 封面文件在本机缓存里的绝对路径（UI 取图用）。
    pub fn artwork_path(&self, hash: String, width: u32) -> String {
        enrich::artwork_file_path(&self.services.config, &hash, width)
            .to_string_lossy()
            .into_owned()
    }

    /// 手动指定曲目封面（ENR-01 的"本地导入"路径）。
    pub async fn set_track_artwork(
        &self,
        id: TrackId,
        artwork_id: Option<ArtworkId>,
    ) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            match artwork_id {
                Some(art) => s.library.set_user_track_artwork(id, art).await?,
                None => s.library.set_track_artwork(id, None).await?,
            }
            if artwork_id.is_some() {
                if let Err(error) = sidecars::persist_for_track(&s, id, true).await {
                    tracing::debug!(
                        target: "core::sidecars",
                        code = %error.code.as_str(),
                        "persisting selected artwork sidecar failed"
                    );
                }
            }
            Ok(())
        })
        .await?;
        self.services.events.emit(CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog,
        });
        Ok(())
    }

    /// 手动在线搜索封面候选（并行查询全部免 Key 封面提供方）。
    pub async fn search_artwork_candidates(
        &self,
        track_id: TrackId,
        title: String,
        artist: String,
        album: Option<String>,
    ) -> Result<Vec<ArtworkSearchResult>> {
        let s = self.services.clone();
        self.run(async move {
            s.enrich
                .manual_artwork_search(&s.library, track_id, title, artist, album)
                .await
        })
        .await
    }

    /// 从在线图片 URL 下载并设置为曲目 / 专辑封面（返回换前状态，可撤销）。
    pub async fn set_artwork_from_url(
        &self,
        url: String,
        track_ids: Vec<TrackId>,
        album_id: Option<AlbumId>,
    ) -> Result<ArtworkChange> {
        let bytes = self
            .run(async move { enrich::fetch_artwork_bytes(&url).await })
            .await?;
        self.set_artwork_from_image(bytes, track_ids, album_id)
            .await
    }

    /// 用用户选的图片当封面（ENR-01 的"本地导入"）。
    ///
    /// 图片走和自动补全一样的流水线：生成各档缩略图、取色、按内容哈希去重，
    /// 只写本机缓存和数据库，不动音频文件。给了 `album_id` 就换专辑封面；
    /// `track_ids` 里的曲目会钉上这张图（盖过它们内嵌的封面）。
    /// 返回换之前的状态，交给 [`Self::restore_artwork`] 可以撤销。
    pub async fn set_artwork_from_image(
        &self,
        image: Vec<u8>,
        track_ids: Vec<TrackId>,
        album_id: Option<AlbumId>,
    ) -> Result<ArtworkChange> {
        check_artwork_image(&image)?;
        if track_ids.is_empty() && album_id.is_none() {
            return Err(LekisError::invalid("没有指定要换封面的曲目或专辑"));
        }
        let s = self.services.clone();
        let change = self
            .run(async move {
                // 先记下原来的封面（撤销用）。
                let mut previous_tracks = Vec::with_capacity(track_ids.len());
                for id in &track_ids {
                    previous_tracks.push((*id, s.library.track_own_artwork(*id).await?));
                }
                let previous_album = match album_id {
                    Some(id) => Some((id, s.library.album_own_artwork(id).await?)),
                    None => None,
                };
                let target = enrich::ArtworkTarget {
                    track_id: None,
                    album_id,
                    replace_album: true,
                };
                let artwork = enrich::store_artwork_bytes(
                    &s.config.cache_dir,
                    &s.library,
                    target,
                    image,
                    "user",
                )
                .await?;
                for id in &track_ids {
                    s.library.set_user_track_artwork(*id, artwork).await?;
                }
                for id in &track_ids {
                    if let Err(error) = sidecars::persist_for_track(&s, *id, true).await {
                        tracing::debug!(
                            target: "core::sidecars",
                            code = %error.code.as_str(),
                            "persisting selected artwork sidecar failed"
                        );
                    }
                }
                if let Some(album_id) = album_id {
                    if let Err(error) = sidecars::persist_for_album(&s, album_id, true).await {
                        tracing::debug!(
                            target: "core::sidecars",
                            code = %error.code.as_str(),
                            "persisting album artwork sidecar failed"
                        );
                    }
                }
                Ok(ArtworkChange {
                    artwork_id: artwork,
                    previous_tracks,
                    previous_album,
                })
            })
            .await?;
        self.emit_library_changed();
        Ok(change)
    }

    /// 把用户选的图片存进封面缓存（缩略图、取色、按内容去重），不挂到任何东西上。
    /// 返回封面 ID，调用方再用它设歌单封面之类（[`Self::set_playlist_artwork`]）。
    pub async fn import_artwork(&self, image: Vec<u8>) -> Result<ArtworkId> {
        check_artwork_image(&image)?;
        let s = self.services.clone();
        self.run(async move {
            let target = enrich::ArtworkTarget {
                track_id: None,
                album_id: None,
                replace_album: false,
            };
            enrich::store_artwork_bytes(&s.config.cache_dir, &s.library, target, image, "user")
                .await
        })
        .await
    }

    /// 撤销 [`Self::set_artwork_from_image`]：把曲目和专辑的封面改回原样。
    pub async fn restore_artwork(&self, change: ArtworkChange) -> Result<()> {
        let s = self.services.clone();
        self.run(async move {
            for (id, previous) in change.previous_tracks {
                s.library.set_track_artwork(id, previous).await?;
                if let Err(error) = sidecars::persist_for_track(&s, id, true).await {
                    tracing::debug!(
                        target: "core::sidecars",
                        code = %error.code.as_str(),
                        "persisting restored artwork sidecar failed"
                    );
                }
            }
            if let Some((id, previous)) = change.previous_album {
                s.library.set_album_artwork(id, previous).await?;
                if let Err(error) = sidecars::persist_for_album(&s, id, true).await {
                    tracing::debug!(
                        target: "core::sidecars",
                        code = %error.code.as_str(),
                        "persisting restored album artwork sidecar failed"
                    );
                }
            }
            Ok(())
        })
        .await?;
        self.emit_library_changed();
        Ok(())
    }
}

impl LekisCore {
    /// Search Spotify albums with a short-lived user-supplied access token saved
    /// through `set_credential` under `lekis.spotify.access_token`. Results are
    /// transient: display them with Spotify branding and their `spotify_url`.
    pub async fn search_spotify_albums(
        &self,
        album: String,
        artist: String,
        market: String,
    ) -> Result<Vec<lekis_enrich::spotify::SpotifyAlbum>> {
        self.library()
            .search_spotify_albums(album, artist, market)
            .await
    }

    /// Search Apple Music using the encrypted platform credential store.
    pub async fn search_apple_albums(
        &self,
        album: String,
        artist: String,
        market: String,
    ) -> Result<Vec<lekis_enrich::apple_music::AppleAlbum>> {
        self.library()
            .search_apple_albums(album, artist, market)
            .await
    }

    /// 对单曲跑一次补全（歌词 + 封面）。
    ///
    /// 分数 ≥ 0.85 的直接应用（写覆盖层 / 封面 / 歌词，不动原文件），
    /// 0.5~0.85 的进待确认队列，< 0.5 丢弃。返回本次的处理统计。
    pub async fn enrich_track(&self, id: TrackId) -> Result<EnrichReport> {
        self.library().enrich_track(id).await
    }

    /// 后台并发补全一批曲目（按专辑去重 + 4 路并发 + 节流事件推送）。
    pub async fn enrich_tracks(&self, ids: Vec<TrackId>) -> Result<EnrichReport> {
        self.library().enrich_tracks(ids).await
    }

    /// 取消正在运行的批量元数据补全。
    pub fn cancel_enrich_batch(&self) {
        self.library().cancel_enrich_batch();
    }

    /// 列出全部内置 + 自定义元数据提供方状态。
    pub async fn enrich_providers_status(&self) -> Result<Vec<EnrichProviderInfo>> {
        self.library().enrich_providers_status().await
    }

    /// 保存内置/自定义提供方开关与顺序。
    pub async fn save_enrich_provider_prefs(
        &self,
        kind: String,
        disabled_ids: Vec<String>,
        order_ids: Vec<String>,
    ) -> Result<()> {
        self.library()
            .save_enrich_provider_prefs(kind, disabled_ids, order_ids)
            .await
    }

    /// 为内置需 Key 提供方保存加密 API Key。
    pub async fn save_enrich_provider_key(
        &self,
        provider_id: String,
        secret: String,
    ) -> Result<()> {
        self.library()
            .save_enrich_provider_key(provider_id, secret)
            .await
    }

    /// 清除内置需 Key 提供方的加密 API Key。
    pub async fn delete_enrich_provider_key(&self, provider_id: String) -> Result<()> {
        self.library().delete_enrich_provider_key(provider_id).await
    }

    /// 列出用户自定义 HTTP API 元数据提供方配置。
    pub async fn list_custom_enrich_apis(&self) -> Result<Vec<CustomEnrichApiConfig>> {
        self.library().list_custom_enrich_apis().await
    }

    /// 新增或更新用户自定义 HTTP API 元数据提供方。
    pub async fn upsert_custom_enrich_api(
        &self,
        cfg: CustomEnrichApiConfig,
        secret: Option<String>,
    ) -> Result<CustomEnrichApiConfig> {
        self.library().upsert_custom_enrich_api(cfg, secret).await
    }

    /// 删除用户自定义 HTTP API 元数据提供方。
    pub async fn delete_custom_enrich_api(&self, id: String) -> Result<()> {
        self.library().delete_custom_enrich_api(id).await
    }

    /// 现场测试指定封面或歌词提供方。
    pub async fn test_enrich_provider(
        &self,
        provider_id: String,
        kind: String,
        title: String,
        artist: String,
        album: Option<String>,
    ) -> Result<EnrichProviderTestResult> {
        self.library()
            .test_enrich_provider(provider_id, kind, title, artist, album)
            .await
    }

    /// 重置全部元数据提供方的熔断器。
    pub fn reset_enrich_circuit_breakers(&self) {
        self.library().reset_enrich_circuit_breakers();
    }

    /// 待确认队列里的一页候选（拉取前先自动清理已有封面的过期封面候选）。
    pub async fn pending_candidates(&self, limit: u32) -> Result<Vec<EnrichCandidateRow>> {
        self.library().pending_candidates(limit).await
    }

    /// 待确认候选总数（"待确认 (N)" 角标用）。
    pub async fn pending_candidate_count(&self) -> Result<u64> {
        self.library().pending_candidate_count().await
    }

    /// 接受一条候选：把内容真正写进库（歌词 / 覆盖层），再改状态。
    pub async fn accept_candidate(&self, id: i64) -> Result<()> {
        self.library().accept_candidate(id).await
    }

    /// 拒绝一条候选。
    pub async fn reject_candidate(&self, id: i64) -> Result<()> {
        self.library().reject_candidate(id).await
    }

    /// 全部接受。
    pub async fn accept_all_candidates(&self) -> Result<u64> {
        self.library().accept_all_candidates().await
    }

    /// 当前生效的歌词（ENR-03）。
    ///
    /// 电台没有歌词：直接返回 `None`，不查库、不发网络请求。
    pub async fn lyrics(&self, id: TrackId) -> Result<Option<Lyrics>> {
        self.library().lyrics(id).await
    }

    /// 显式重试在线歌词查找，绕过短期失败缓存；保留当前已选择的版本。
    pub async fn retry_lyrics(&self, id: TrackId) -> Result<Option<Lyrics>> {
        self.library().retry_lyrics(id).await
    }

    /// 将已存储的版本设为当前歌词（验证该版本确实属于此曲目）。
    pub async fn activate_lyrics(&self, id: TrackId, lyrics_id: i64) -> Result<()> {
        self.library().activate_lyrics(id, lyrics_id).await
    }

    /// 这首歌所有可用歌词（按来源优先级排序，供用户切换）。
    pub async fn lyrics_versions(&self, id: TrackId) -> Result<Vec<LyricsRow>> {
        self.library().lyrics_versions(id).await
    }

    /// Read local lyric versions with recording details for manual selection.
    pub async fn stored_lyric_versions(
        &self,
        id: TrackId,
    ) -> Result<Vec<lekis_library::LyricSearchVersion>> {
        self.library().stored_lyric_versions(id).await
    }

    /// Search edited tags without changing track metadata or its selected lyrics.
    pub async fn search_lyric_versions(
        &self,
        id: TrackId,
        title: String,
        artist: String,
    ) -> Result<Vec<lekis_library::LyricSearchVersion>> {
        self.library()
            .search_lyric_versions(id, title, artist)
            .await
    }

    /// 手动导入 / 粘贴歌词（ENR-07）。
    pub async fn set_lyrics(&self, id: TrackId, lyrics: Lyrics) -> Result<i64> {
        self.library().set_lyrics(id, lyrics).await
    }

    /// 调整歌词整体偏移（ENR-07）。
    pub async fn set_lyrics_offset(&self, id: TrackId, offset_ms: i32) -> Result<()> {
        self.library().set_lyrics_offset(id, offset_ms).await
    }

    /// 曲目的生效封面（曲目级优先，回落专辑级）。电台没有本地封面。
    pub async fn artwork(&self, id: TrackId) -> Result<Option<lekis_library::ArtworkRow>> {
        self.library().artwork(id).await
    }

    /// 封面文件在本机缓存里的绝对路径（UI 取图用）。
    pub fn artwork_path(&self, hash: String, width: u32) -> String {
        self.library().artwork_path(hash, width)
    }

    /// 手动指定曲目封面（ENR-01 的"本地导入"路径）。
    pub async fn set_track_artwork(
        &self,
        id: TrackId,
        artwork_id: Option<ArtworkId>,
    ) -> Result<()> {
        self.library().set_track_artwork(id, artwork_id).await
    }

    /// 手动在线搜索封面候选（并行查询全部免 Key 封面提供方）。
    pub async fn search_artwork_candidates(
        &self,
        track_id: TrackId,
        title: String,
        artist: String,
        album: Option<String>,
    ) -> Result<Vec<ArtworkSearchResult>> {
        self.library()
            .search_artwork_candidates(track_id, title, artist, album)
            .await
    }

    /// 从在线图片 URL 下载并设置为曲目 / 专辑封面（返回换前状态，可撤销）。
    pub async fn set_artwork_from_url(
        &self,
        url: String,
        track_ids: Vec<TrackId>,
        album_id: Option<AlbumId>,
    ) -> Result<ArtworkChange> {
        self.library()
            .set_artwork_from_url(url, track_ids, album_id)
            .await
    }

    /// 用用户选的图片当封面（ENR-01 的"本地导入"）。
    ///
    /// 图片走和自动补全一样的流水线：生成各档缩略图、取色、按内容哈希去重，
    /// 只写本机缓存和数据库，不动音频文件。给了 `album_id` 就换专辑封面；
    /// `track_ids` 里的曲目会钉上这张图（盖过它们内嵌的封面）。
    /// 返回换之前的状态，交给 [`Self::restore_artwork`] 可以撤销。
    pub async fn set_artwork_from_image(
        &self,
        image: Vec<u8>,
        track_ids: Vec<TrackId>,
        album_id: Option<AlbumId>,
    ) -> Result<ArtworkChange> {
        self.library()
            .set_artwork_from_image(image, track_ids, album_id)
            .await
    }

    /// 把用户选的图片存进封面缓存（缩略图、取色、按内容去重），不挂到任何东西上。
    /// 返回封面 ID，调用方再用它设歌单封面之类（[`Self::set_playlist_artwork`]）。
    pub async fn import_artwork(&self, image: Vec<u8>) -> Result<ArtworkId> {
        self.library().import_artwork(image).await
    }

    /// 撤销 [`Self::set_artwork_from_image`]：把曲目和专辑的封面改回原样。
    pub async fn restore_artwork(&self, change: ArtworkChange) -> Result<()> {
        self.library().restore_artwork(change).await
    }
}
