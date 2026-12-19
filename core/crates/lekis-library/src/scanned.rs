//! 扫描结果入库。
//!
//! 扫描器把一批 [`ScannedFile`] 交给 [`Library::upsert_scanned`]，这里负责：
//! 写 `file` 表 → 按规范化名称合并艺人和专辑 → 生成或复用曲目 → 关联 `track_file` → 更新搜索索引。

use crate::db::DbResultExt;
use crate::normalize::{norm_key, sort_key};
use crate::Library;
use lekis_types::{now_ms, AudioProps, ReplayGain, Result, SourceId, TrackUid};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 音质打分（SRC-13）。同一个曲目有多个文件时，`lekis-core` 按这个分数选源。
///
/// 分数只有相对意义：无损 > 有损，位深 / 采样率 / 码率越高越好。范围 0..=1000。
pub fn quality_score(audio: Option<&AudioProps>) -> i64 {
    let Some(a) = audio else {
        // 没有音频属性（例如服务器源只给了标题）：比任何已知的有损文件都低。
        return 10;
    };
    let mut score: i64 = if a.codec.is_lossless() { 600 } else { 200 };
    score += match a.bit_depth {
        Some(b) if b >= 32 => 120,
        Some(b) if b >= 24 => 100,
        Some(b) if b >= 16 => 60,
        Some(_) => 20,
        None => 0,
    };
    score += match a.sample_rate {
        sr if sr >= 192_000 => 180,
        sr if sr >= 96_000 => 140,
        sr if sr >= 88_200 => 120,
        sr if sr >= 48_000 => 80,
        sr if sr > 0 => 40,
        _ => 0,
    };
    if !a.codec.is_lossless() {
        // 有损格式的码率最多再补 200 分（1600kbps 封顶）。
        score += (i64::from(a.bitrate_kbps.unwrap_or(0)) / 8).min(200);
    }
    score.min(1000)
}

/// 从文件标签里读出来的信息（扫描器填充）。
///
/// 可以序列化，这样能原样写进 NAS 共享索引（`lekis-scanner::shared_index` 的
/// `ShardEntry::tags_blob` 就是它的 CBOR 编码）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ScannedTags {
    /// 标题（没有标签时由扫描器用文件名代替）。
    pub title: String,
    /// 曲目艺人（多值标签已经拆分好）。
    pub artists: Vec<String>,
    /// 专辑。
    pub album: Option<String>,
    /// 专辑艺人。
    pub album_artists: Vec<String>,
    /// 曲目号。
    pub track_no: Option<u32>,
    /// 碟片号。
    pub disc_no: Option<u32>,
    /// 年份。
    pub year: Option<i32>,
    /// 流派。
    pub genres: Vec<String>,
    /// 作曲家（LIB-02 / 古典与原声）。
    #[serde(default)]
    pub composer: Option<String>,
    /// 作品名（古典音乐 Work / ContentGroup）。
    #[serde(default)]
    pub work: Option<String>,
    /// 乐章名（古典音乐 Movement）。
    #[serde(default)]
    pub movement: Option<String>,
    /// 时长（毫秒）。
    pub duration_ms: u64,
    /// MusicBrainz 录音 ID。
    pub mbid_recording: Option<String>,
    /// 音频属性。
    pub audio: Option<AudioProps>,
    /// ReplayGain。
    pub replaygain: ReplayGain,
}

/// 扫描到的一个文件。
#[derive(Debug, Clone)]
pub struct ScannedFile {
    /// 音源。
    pub source_id: SourceId,
    /// 相对路径（`VfsPath` 的字符串形式）。
    pub path: String,
    /// 大小。
    pub size: u64,
    /// 修改时间。
    pub mtime_ms: i64,
    /// 标签。
    pub tags: ScannedTags,
}

/// 入库统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpsertStats {
    /// 新增文件。
    pub added: u64,
    /// 更新文件。
    pub updated: u64,
}

/// 扫描后侧车歌词 / `.lekis-meta.json` 回填目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarHydrateTarget {
    /// 曲目 ID。
    pub track_id: lekis_types::TrackId,
    /// 相对音源根目录的文件路径。
    pub path: String,
    /// 是否已有生效歌词。
    pub has_active_lyrics: bool,
    /// 当前生效歌词的偏移（毫秒）。
    pub lyrics_offset_ms: i32,
    /// 是否已有补全覆盖层。
    pub has_overlay: bool,
    /// 是否已有手工标签覆盖层。
    pub has_tag_overrides: bool,
}

/// 一张 CUE 分轨表拆出来的单首分轨。
#[derive(Debug, Clone)]
pub struct CueTrackSlice {
    /// 分轨起始毫秒（`INDEX 01`）。
    pub start_ms: u64,
    /// 分轨结束毫秒（最后一首为 `None`，播放到整轨文件末尾）。
    pub end_ms: Option<u64>,
    /// 该分轨的元数据标签（已带分轨时长和整轨音频属性）。
    pub tags: ScannedTags,
}

impl Library {
    /// 批量写入扫描结果（一个事务）。
    pub async fn upsert_scanned(&self, batch: Vec<ScannedFile>) -> Result<UpsertStats> {
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let mut stats = UpsertStats::default();
            let mut relinked = false;
            for file in &batch {
                let outcome = upsert_one(&tx, file)?;
                relinked |= outcome.relinked;
                if outcome.is_new {
                    stats.added += 1;
                } else {
                    stats.updated += 1;
                }
            }
            // 有文件换了曲目（标签改了、或者之前只用文件名兜底），原来的曲目可能成了孤儿。
            if relinked {
                sweep_orphans(&tx)?;
            }
            tx.commit().db()?;
            Ok(stats)
        })
        .await
    }

    /// 将一个整轨音频文件按 `.cue` 拆成多首曲目写入（原子事务）。
    ///
    /// - 同一个底层 `file` 行会被所有分轨共享；
    /// - 之前挂在这个 `file_id` 下的旧整轨行或旧分轨行会被清理，孤儿曲目自动清扫；
    /// - 每条 `track_file` 写入 `start_ms` / `end_ms` / `cue_path`，播放时由 `BoundedDecoder` 精准裁剪。
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_cue_file(
        &self,
        source_id: SourceId,
        audio_path: String,
        size: u64,
        mtime_ms: i64,
        audio: Option<AudioProps>,
        cue_path: String,
        slices: Vec<CueTrackSlice>,
    ) -> Result<UpsertStats> {
        if slices.is_empty() {
            return Ok(UpsertStats::default());
        }
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let now = now_ms();
            let audio_json = audio
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(json_err)?;

            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM file WHERE source_id = ?1 AND path = ?2",
                    params![source_id.0, audio_path],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            let is_new = existing.is_none();

            let file_id: i64 = tx
                .query_row(
                    "INSERT INTO file (source_id, path, size, mtime_ms, scan_state, audio_json, last_seen_at)
                     VALUES (?1, ?2, ?3, ?4, 'tagged', ?5, ?6)
                     ON CONFLICT (source_id, path) DO UPDATE SET
                       size = excluded.size, mtime_ms = excluded.mtime_ms, scan_state = 'tagged',
                       scan_error = NULL, audio_json = excluded.audio_json, last_seen_at = excluded.last_seen_at
                     RETURNING id",
                    params![source_id.0, audio_path, size as i64, mtime_ms, audio_json, now],
                    |r| r.get(0),
                )
                .db()?;

            // 先清掉该底层文件先前的关联（无论是旧的未拆分整轨还是旧版 CUE 分轨）。
            tx.execute(
                "DELETE FROM track_file WHERE file_id = ?1",
                params![file_id],
            )
            .db()?;

            let mut stats = UpsertStats::default();
            for slice in &slices {
                let t = &slice.tags;
                let artist_line = t.artists.join(" / ");
                let album_artist_line = display_album_artist(&t.album_artists, &artist_line);
                let group_key = album_group_key(source_id, &audio_path);
                let album_id = match &t.album {
                    Some(title) if !title.trim().is_empty() => {
                        Some(upsert_album(&tx, &group_key, title, &album_artist_line, t.year, now)?)
                    }
                    _ => None,
                };
                let uid = match &t.mbid_recording {
                    Some(mbid) => TrackUid::from_mbid(mbid),
                    None => TrackUid::from_metadata(
                        &artist_line,
                        &t.title,
                        t.album.as_deref().unwrap_or(""),
                        t.duration_ms,
                    ),
                };
                let replaygain_json = serde_json::to_string(&t.replaygain).map_err(json_err)?;
                let quality_badge = t
                    .audio
                    .as_ref()
                    .or(audio.as_ref())
                    .map(AudioProps::quality_badge);

                let track_id: i64 = tx
                    .query_row(
                        "INSERT INTO track (uid, title, title_sort_key, artist_line, album_id, track_no, disc_no,
                                            year, duration_ms, mbid_recording, replaygain_json, quality_badge,
                                            composer, work, movement, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)
                         ON CONFLICT (uid) DO UPDATE SET
                           title = excluded.title, title_sort_key = excluded.title_sort_key,
                           artist_line = excluded.artist_line, album_id = excluded.album_id,
                           track_no = excluded.track_no, disc_no = excluded.disc_no, year = excluded.year,
                           duration_ms = excluded.duration_ms, replaygain_json = excluded.replaygain_json,
                           quality_badge = excluded.quality_badge,
                           composer = COALESCE(excluded.composer, track.composer),
                           work = COALESCE(excluded.work, track.work),
                           movement = COALESCE(excluded.movement, track.movement),
                           updated_at = excluded.updated_at
                         RETURNING id",
                        params![
                            uid.0,
                            t.title,
                            sort_key(&t.title),
                            artist_line,
                            album_id,
                            t.track_no,
                            t.disc_no,
                            t.year,
                            t.duration_ms as i64,
                            t.mbid_recording,
                            replaygain_json,
                            quality_badge,
                            t.composer,
                            t.work,
                            t.movement,
                            now
                        ],
                        |r| r.get(0),
                    )
                    .db()?;

                let score = quality_score(t.audio.as_ref().or(audio.as_ref()));
                tx.execute(
                    "INSERT INTO track_file (track_id, file_id, source_id, external_id, quality_score, start_ms, end_ms, cue_path)
                     VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7)
                     ON CONFLICT (track_id, source_id, file_id, external_id)
                     DO UPDATE SET quality_score = excluded.quality_score,
                                   start_ms = excluded.start_ms,
                                   end_ms = excluded.end_ms,
                                   cue_path = excluded.cue_path",
                    params![
                        track_id,
                        file_id,
                        source_id.0,
                        score,
                        slice.start_ms as i64,
                        slice.end_ms.map(|v| v as i64),
                        cue_path,
                    ],
                )
                .db()?;

                for (pos, name) in t.artists.iter().enumerate() {
                    let artist_id = upsert_artist(&tx, name)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO track_artist (track_id, artist_id, role, position)
                         VALUES (?1, ?2, 'main', ?3)",
                        params![track_id, artist_id, pos as i64],
                    )
                    .db()?;
                    crate::browse::ensure_artist_index(&tx, artist_id)?;
                }
                crate::browse::ensure_album_index(&tx, album_id)?;
                tx.execute(
                    "DELETE FROM track_genre WHERE track_id = ?1",
                    params![track_id],
                )
                .db()?;
                for name in &t.genres {
                    let name = name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let genre_id: i64 = tx
                        .query_row(
                            "INSERT INTO genre (name) VALUES (?1)
                             ON CONFLICT (name) DO UPDATE SET name = genre.name
                             RETURNING id",
                            params![name],
                            |r| r.get(0),
                        )
                        .db()?;
                    tx.execute(
                        "INSERT OR IGNORE INTO track_genre (track_id, genre_id) VALUES (?1, ?2)",
                        params![track_id, genre_id],
                    )
                    .db()?;
                }
                crate::browse::refresh_track_index(&tx, track_id)?;
                if is_new {
                    stats.added += 1;
                } else {
                    stats.updated += 1;
                }
            }

            sweep_orphans(&tx)?;
            tx.commit().db()?;
            Ok(stats)
        })
        .await
    }

    /// 刷新已匹配 `(source_id, path, size, mtime_ms)` 的 `last_seen_at`，返回本地库里
    /// 缺失或版本不一致的路径列表（供扫描器按需从共享索引导入或重新读标签）。
    pub async fn touch_files_missing(
        &self,
        source_id: SourceId,
        files: Vec<(String, u64, i64)>,
    ) -> Result<Vec<String>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let now = now_ms();
            let mut missing = Vec::new();
            {
                let mut stmt = tx
                    .prepare_cached(
                        "UPDATE file SET last_seen_at = ?5
                         WHERE source_id = ?1 AND path = ?2 AND size = ?3 AND mtime_ms = ?4",
                    )
                    .db()?;
                for (path, size, mtime_ms) in files {
                    let updated = stmt
                        .execute(params![source_id.0, &path, size as i64, mtime_ms, now])
                        .db()?;
                    if updated == 0 {
                        missing.push(path);
                    }
                }
            }
            tx.commit().db()?;
            Ok(missing)
        })
        .await
    }

    /// 列出某个音源在本地库中已记录的 `(path, size, mtime_ms)`（增量扫描兜底用，
    /// 即使共享目录只读或关闭了共享索引，同设备重复扫描也无需重读标签）。
    pub async fn source_file_index(&self, source_id: SourceId) -> Result<Vec<(String, u64, i64)>> {
        self.read(move |conn| {
            let mut stmt = conn
                .prepare_cached("SELECT path, size, mtime_ms FROM file WHERE source_id = ?1")
                .db()?;
            let rows = stmt
                .query_map(params![source_id.0], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?.max(0) as u64,
                        r.get::<_, i64>(2)?,
                    ))
                })
                .db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().db()
        })
        .await
    }

    /// 列出某个音源下 `dir` 目录（不含更深子目录）中已入库文件的相对路径集合，
    /// 以及 `dir` 下已包含任意已入库文件的直属子文件夹名集合（用于远端浏览展示“已入库”标记）。
    pub async fn imported_in_dir(
        &self,
        source_id: SourceId,
        dir: &str,
    ) -> Result<(
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    )> {
        let dir = dir.trim_matches('/').to_string();
        let (prefix, lo, hi) = if dir.is_empty() {
            (String::new(), String::new(), char::MAX.to_string())
        } else {
            let p = format!("{dir}/");
            (p.clone(), p, format!("{dir}0"))
        };
        self.read(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT f.path
                       FROM file f
                       JOIN track_file tf ON tf.file_id = f.id
                      WHERE f.source_id = ?1 AND f.path > ?2 AND f.path < ?3",
                )
                .db()?;
            let rows = stmt
                .query_map(params![source_id.0, lo, hi], |r| r.get::<_, String>(0))
                .db()?;
            let mut files = std::collections::HashSet::new();
            let mut folders = std::collections::HashSet::new();
            for row in rows {
                let path = row.db()?;
                let Some(rest) = path.strip_prefix(&prefix) else {
                    continue;
                };
                match rest.split_once('/') {
                    Some((child, _)) if !child.is_empty() => {
                        folders.insert(child.to_string());
                    }
                    Some(_) => {}
                    None => {
                        files.insert(path);
                    }
                }
            }
            Ok((files, folders))
        })
        .await
    }

    /// 按 `(source_id, path)` 批量查询已入库文件对应的首个 `TrackId`（远端直连点播时优先复用库内曲目）。
    pub async fn find_track_ids_by_paths(
        &self,
        source_id: SourceId,
        paths: Vec<String>,
    ) -> Result<HashMap<String, lekis_types::TrackId>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        self.read(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT tf.track_id
                       FROM file f
                       JOIN track_file tf ON tf.file_id = f.id
                      WHERE f.source_id = ?1 AND f.path = ?2
                      ORDER BY tf.track_id
                      LIMIT 1",
                )
                .db()?;
            let mut found = HashMap::new();
            for path in paths {
                if let Some(tid) = stmt
                    .query_row(params![source_id.0, &path], |r| r.get::<_, i64>(0))
                    .optional()
                    .db()?
                {
                    found.insert(path, lekis_types::TrackId(tid));
                }
            }
            Ok(found)
        })
        .await
    }

    /// 检查 `source_id` 的 `dir` 目录（不含子目录）中是否存在不属于 `album_id` 的曲目。
    ///
    /// 用于避免把某首歌的专辑封面写成 `cover.jpg` 污染混合单曲/下载目录。
    pub async fn dir_has_other_album(
        &self,
        source_id: SourceId,
        dir: &str,
        album_id: lekis_types::AlbumId,
    ) -> Result<bool> {
        let dir = dir.trim_matches('/').to_string();
        self.read(move |conn| {
            let exists: bool = if dir.is_empty() {
                conn.query_row(
                    "SELECT EXISTS(
                       SELECT 1
                         FROM file f
                         JOIN track_file tf ON tf.file_id = f.id
                         JOIN track t ON t.id = tf.track_id
                        WHERE f.source_id = ?1
                          AND instr(f.path, '/') = 0
                          AND (t.album_id IS NULL OR t.album_id != ?2)
                     )",
                    params![source_id.0, album_id.0],
                    |r| r.get(0),
                )
                .db()?
            } else {
                let prefix = format!("{dir}/");
                conn.query_row(
                    "SELECT EXISTS(
                       SELECT 1
                         FROM file f
                         JOIN track_file tf ON tf.file_id = f.id
                         JOIN track t ON t.id = tf.track_id
                        WHERE f.source_id = ?1
                          AND substr(f.path, 1, length(?2)) = ?2
                          AND instr(substr(f.path, length(?2) + 1), '/') = 0
                          AND (t.album_id IS NULL OR t.album_id != ?3)
                     )",
                    params![source_id.0, prefix, album_id.0],
                    |r| r.get(0),
                )
                .db()?
            };
            Ok(exists)
        })
        .await
    }

    /// 列出某文件系统源下需要检查侧车歌词 / `.lekis-meta.json` 的普通曲目文件（排除 CUE 分轨）。
    pub async fn sidecar_hydrate_targets(
        &self,
        source_id: SourceId,
        limit: usize,
    ) -> Result<Vec<SidecarHydrateTarget>> {
        self.read(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT t.id,
                            f.path,
                            EXISTS(
                              SELECT 1 FROM lyrics l
                               WHERE l.track_id = t.id AND l.is_active = 1
                            ) AS has_lyrics,
                            COALESCE(
                              (SELECT l.offset_ms FROM lyrics l
                                WHERE l.track_id = t.id AND l.is_active = 1
                                ORDER BY l.created_at DESC, l.id DESC LIMIT 1),
                              0
                            ) AS lyrics_offset_ms,
                            (t.overlay_json IS NOT NULL AND t.overlay_json != '') AS has_overlay,
                            (t.tag_overrides_json IS NOT NULL AND t.tag_overrides_json != '') AS has_tag_overrides
                       FROM file f
                       JOIN track_file tf ON tf.file_id = f.id
                       JOIN track t ON t.id = tf.track_id
                      WHERE tf.source_id = ?1
                        AND (tf.cue_path IS NULL OR tf.cue_path = '')
                        AND f.path != ''
                      ORDER BY f.path, t.id
                      LIMIT ?2",
                )
                .db()?;
            let rows = stmt
                .query_map(params![source_id.0, limit as i64], |r| {
                    Ok(SidecarHydrateTarget {
                        track_id: lekis_types::TrackId(r.get(0)?),
                        path: r.get(1)?,
                        has_active_lyrics: r.get(2)?,
                        lyrics_offset_ms: r.get::<_, i64>(3)? as i32,
                        has_overlay: r.get(4)?,
                        has_tag_overrides: r.get(5)?,
                    })
                })
                .db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().db()
        })
        .await
    }

    /// 刷新一批文件的 `last_seen_at`，不动标签（增量扫描用，LIB-04）。
    ///
    /// `files` 是 `(path, size, mtime_ms)`；`size` / `mtime_ms` 只用于日志和将来的校验，
    /// 这里只更新 `last_seen_at`——因为调用方已经确认这三者都没变。
    ///
    /// 返回真正命中的行数。命中数小于传入条数说明这些文件在库里并没有行
    /// （摘要来自别的设备写的共享索引，或者本地库被重建过）；调用方据此决定要不要真读标签。
    pub async fn touch_files(
        &self,
        source_id: SourceId,
        files: Vec<(String, u64, i64)>,
    ) -> Result<u64> {
        if files.is_empty() {
            return Ok(0);
        }
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let now = now_ms();
            let mut touched = 0u64;
            {
                let mut stmt = tx
                    .prepare_cached(
                        "UPDATE file SET last_seen_at = ?3 WHERE source_id = ?1 AND path = ?2",
                    )
                    .db()?;
                for (path, _size, _mtime_ms) in &files {
                    touched += stmt.execute(params![source_id.0, path, now]).db()? as u64;
                }
            }
            tx.commit().db()?;
            Ok(touched)
        })
        .await
    }

    /// 把 `dirs` 这些目录下（含子目录）的文件都标成"这次见过"，返回刷新的行数。
    ///
    /// 扫描时某些目录没能完整列出（读取失败、条目太多）：里面的文件不能被
    /// [`Self::remove_unseen_files`] 当成已删除。
    pub async fn touch_files_under(&self, source_id: SourceId, dirs: Vec<String>) -> Result<u64> {
        if dirs.is_empty() {
            return Ok(0);
        }
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let now = now_ms();
            let mut touched = 0u64;
            {
                // 用前缀比较而不是 LIKE：文件名里的 `%` / `_` 不会被当成通配符。
                let mut stmt = tx
                    .prepare_cached(
                        "UPDATE file SET last_seen_at = ?3
                         WHERE source_id = ?1
                           AND substr(path, 1, length(?2)) = ?2",
                    )
                    .db()?;
                for dir in &dirs {
                    let prefix = format!("{}/", dir.trim_end_matches('/'));
                    touched += stmt.execute(params![source_id.0, prefix, now]).db()? as u64;
                }
            }
            tx.commit().db()?;
            Ok(touched)
        })
        .await
    }

    /// 这个音源里曲目时长为 0 的文件路径。
    ///
    /// 时长 0 基本就是标签没读出来、只用文件名兜底的文件（旧版扫描器读不了
    /// 内嵌大封面的文件）。扫描器对这些文件不走"没变就复用"，而是重读一次。
    pub async fn zero_duration_paths(&self, source_id: SourceId) -> Result<Vec<String>> {
        self.read(move |conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT DISTINCT f.path FROM file f
                     JOIN track_file tf ON tf.file_id = f.id
                     JOIN track t ON t.id = tf.track_id
                     WHERE f.source_id = ?1 AND t.duration_ms <= 0",
                )
                .db()?;
            let rows = stmt
                .query_map(params![source_id.0], |r| r.get::<_, String>(0))
                .db()?;
            rows.collect::<std::result::Result<Vec<_>, _>>().db()
        })
        .await
    }

    /// 读出一个音源下所有已入库文件及其标签（写 NAS 共享索引用，LIB-05）。
    ///
    /// 标签要从 `track` / `artist` / `album` / `genre` 几张表拼回来，所以这里一次读全量。
    pub async fn scannable_files(&self, source_id: SourceId) -> Result<Vec<ScannedFile>> {
        self.read(move |c| {
            let mut stmt = c
                .prepare_cached(
                    "SELECT f.id, f.path, f.size, f.mtime_ms, f.audio_json,
                            t.title, a.title, t.track_no, t.disc_no, t.year,
                            t.duration_ms, t.mbid_recording, t.replaygain_json
                     FROM file f
                     LEFT JOIN track_file tf ON tf.file_id = f.id
                     LEFT JOIN track t ON t.id = tf.track_id
                     LEFT JOIN album a ON a.id = t.album_id
                     WHERE f.source_id = ?1
                       AND (tf.cue_path IS NULL OR tf.cue_path = '')
                     ORDER BY f.path",
                )
                .db()?;
            let mut files: Vec<ScannedFile> = stmt
                .query_map(params![source_id.0], |r| {
                    let audio_json: Option<String> = r.get(4)?;
                    let replaygain_json: Option<String> = r.get(12)?;
                    let audio: Option<AudioProps> = audio_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str(s).ok());
                    let replaygain: ReplayGain = replaygain_json
                        .as_deref()
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or_default();
                    let duration_ms = r.get::<_, Option<i64>>(10)?.unwrap_or(0).max(0) as u64;
                    Ok(ScannedFile {
                        source_id,
                        path: r.get(1)?,
                        size: r.get::<_, i64>(2)?.max(0) as u64,
                        mtime_ms: r.get(3)?,
                        tags: ScannedTags {
                            title: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                            artists: Vec::new(),
                            album: r.get(6)?,
                            album_artists: Vec::new(),
                            track_no: r.get(7)?,
                            disc_no: r.get(8)?,
                            year: r.get(9)?,
                            genres: Vec::new(),
                            duration_ms,
                            mbid_recording: r.get(11)?,
                            audio,
                            replaygain,
                            ..Default::default()
                        },
                    })
                })
                .db()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .db()?;

            // 一个文件可能挂在多首曲目上（同一文件被多个曲目引用），按路径去重即可。
            files.sort_by(|a, b| a.path.cmp(&b.path));
            files.dedup_by(|a, b| a.path == b.path);
            if files.is_empty() {
                return Ok(files);
            }

            // 曲目艺人（`role = 'main'`，按 position 排）。
            let mut artists: HashMap<String, Vec<String>> = HashMap::new();
            {
                let mut stmt = c
                    .prepare_cached(
                        "SELECT f.path, ar.name
                         FROM file f
                         JOIN track_file tf ON tf.file_id = f.id
                         JOIN track_artist ta ON ta.track_id = tf.track_id
                         JOIN artist ar ON ar.id = ta.artist_id
                         WHERE f.source_id = ?1 AND ta.role = 'main'
                         ORDER BY f.path, ta.position",
                    )
                    .db()?;
                let rows = stmt
                    .query_map(params![source_id.0], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .db()?;
                for row in rows {
                    let (path, name) = row.db()?;
                    artists.entry(path).or_default().push(name);
                }
            }

            // 专辑艺人。
            let mut album_artists: HashMap<String, Vec<String>> = HashMap::new();
            {
                let mut stmt = c
                    .prepare_cached(
                        "SELECT f.path, ar.name
                         FROM file f
                         JOIN track_file tf ON tf.file_id = f.id
                         JOIN track t ON t.id = tf.track_id
                         JOIN album_artist aa ON aa.album_id = t.album_id
                         JOIN artist ar ON ar.id = aa.artist_id
                         WHERE f.source_id = ?1
                         ORDER BY f.path, aa.position",
                    )
                    .db()?;
                let rows = stmt
                    .query_map(params![source_id.0], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .db()?;
                for row in rows {
                    let (path, name) = row.db()?;
                    album_artists.entry(path).or_default().push(name);
                }
            }

            // 流派。
            let mut genres: HashMap<String, Vec<String>> = HashMap::new();
            {
                let mut stmt = c
                    .prepare_cached(
                        "SELECT f.path, g.name
                         FROM file f
                         JOIN track_file tf ON tf.file_id = f.id
                         JOIN track_genre tg ON tg.track_id = tf.track_id
                         JOIN genre g ON g.id = tg.genre_id
                         WHERE f.source_id = ?1
                         ORDER BY f.path, g.name",
                    )
                    .db()?;
                let rows = stmt
                    .query_map(params![source_id.0], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })
                    .db()?;
                for row in rows {
                    let (path, name) = row.db()?;
                    genres.entry(path).or_default().push(name);
                }
            }

            for file in &mut files {
                if let Some(list) = artists.remove(&file.path) {
                    file.tags.artists = list;
                }
                if let Some(list) = album_artists.remove(&file.path) {
                    file.tags.album_artists = list;
                }
                if let Some(list) = genres.remove(&file.path) {
                    file.tags.genres = list;
                }
            }
            Ok(files)
        })
        .await
    }

    /// 原地补全已入库曲目（如快速入库阶段仅按文件名生成的曲目）的真实音频标签，
    /// 不改变当前 `track.id`，避免打断正在播放的队列或 UI 引用。
    pub async fn hydrate_track_tags_in_place(
        &self,
        track_id: lekis_types::TrackId,
        source_id: SourceId,
        path: String,
        tags: ScannedTags,
    ) -> Result<bool> {
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT id FROM track WHERE id = ?1",
                    params![track_id.0],
                    |r| r.get(0),
                )
                .optional()
                .db()?;
            if exists.is_none() {
                return Ok(false);
            }
            let now = now_ms();
            let audio_json = tags
                .audio
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(json_err)?;
            let replaygain_json = serde_json::to_string(&tags.replaygain).map_err(json_err)?;
            let quality_badge = tags.audio.as_ref().map(AudioProps::quality_badge);
            let artist_line = tags.artists.join(" / ");
            let album_artist_line = display_album_artist(&tags.album_artists, &artist_line);
            let group_key = album_group_key(source_id, &path);
            let album_id = match &tags.album {
                Some(title) if !title.trim().is_empty() => {
                    Some(upsert_album(&tx, &group_key, title, &album_artist_line, tags.year, now)?)
                }
                _ => None,
            };

            tx.execute(
                "UPDATE track
                    SET title = ?2, title_sort_key = ?3, artist_line = ?4, album_id = ?5,
                        track_no = ?6, disc_no = ?7, year = ?8, duration_ms = ?9,
                        mbid_recording = COALESCE(?10, mbid_recording),
                        replaygain_json = ?11, quality_badge = ?12,
                        composer = COALESCE(?13, composer),
                        work = COALESCE(?14, work),
                        movement = COALESCE(?15, movement),
                        updated_at = ?16
                  WHERE id = ?1",
                params![
                    track_id.0,
                    tags.title,
                    sort_key(&tags.title),
                    artist_line,
                    album_id,
                    tags.track_no,
                    tags.disc_no,
                    tags.year,
                    tags.duration_ms as i64,
                    tags.mbid_recording,
                    replaygain_json,
                    quality_badge,
                    tags.composer,
                    tags.work,
                    tags.movement,
                    now,
                ],
            )
            .db()?;

            let score = quality_score(tags.audio.as_ref());
            if let Some(file_id) = tx
                .query_row(
                    "SELECT id FROM file WHERE source_id = ?1 AND path = ?2",
                    params![source_id.0, path],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .db()?
            {
                tx.execute(
                    "UPDATE file SET audio_json = ?2, scan_state = 'tagged', scan_error = NULL WHERE id = ?1",
                    params![file_id, audio_json],
                )
                .db()?;
                tx.execute(
                    "UPDATE track_file SET quality_score = ?3 WHERE track_id = ?1 AND file_id = ?2",
                    params![track_id.0, file_id, score],
                )
                .db()?;
            }

            tx.execute(
                "DELETE FROM track_artist WHERE track_id = ?1 AND role = 'main'",
                params![track_id.0],
            )
            .db()?;
            for (pos, name) in tags.artists.iter().enumerate() {
                if name.trim().is_empty() {
                    continue;
                }
                let artist_id = upsert_artist(&tx, name)?;
                tx.execute(
                    "INSERT OR IGNORE INTO track_artist (track_id, artist_id, role, position)
                     VALUES (?1, ?2, 'main', ?3)",
                    params![track_id.0, artist_id, pos as i64],
                )
                .db()?;
                crate::browse::ensure_artist_index(&tx, artist_id)?;
            }
            if let Some(aid) = album_id {
                for (pos, name) in tags.album_artists.iter().enumerate() {
                    if name.trim().is_empty() {
                        continue;
                    }
                    let artist_id = upsert_artist(&tx, name)?;
                    tx.execute(
                        "INSERT OR IGNORE INTO album_artist (album_id, artist_id, position)
                         VALUES (?1, ?2, ?3)",
                        params![aid, artist_id, pos as i64],
                    )
                    .db()?;
                    crate::browse::ensure_artist_index(&tx, artist_id)?;
                }
            }
            crate::browse::ensure_album_index(&tx, album_id)?;
            tx.execute(
                "DELETE FROM track_genre WHERE track_id = ?1",
                params![track_id.0],
            )
            .db()?;
            for name in &tags.genres {
                let name = name.trim();
                if name.is_empty() {
                    continue;
                }
                let genre_id: i64 = tx
                    .query_row(
                        "INSERT INTO genre (name) VALUES (?1)
                         ON CONFLICT (name) DO UPDATE SET name = genre.name
                         RETURNING id",
                        params![name],
                        |r| r.get(0),
                    )
                    .db()?;
                tx.execute(
                    "INSERT OR IGNORE INTO track_genre (track_id, genre_id) VALUES (?1, ?2)",
                    params![track_id.0, genre_id],
                )
                .db()?;
            }
            crate::browse::refresh_track_index(&tx, track_id.0)?;
            sweep_orphans(&tx)?;
            tx.commit().db()?;
            Ok(true)
        })
        .await
    }

    /// 删除某个音源下 `last_seen_at < before` 的文件（扫描结束后调用，清理已经不存在的文件）。
    ///
    /// 文件删掉后，可能有曲目 / 专辑 / 艺人变成孤儿，所以紧接着清理空壳并重建搜索索引（LIB-04）。
    pub async fn remove_unseen_files(&self, source_id: SourceId, before: i64) -> Result<u64> {
        self.write(move |conn| {
            let tx = conn.transaction().db()?;
            let n = tx
                .execute(
                    "DELETE FROM file WHERE source_id = ?1 AND last_seen_at < ?2",
                    params![source_id.0, before],
                )
                .db()?;
            if n > 0 {
                sweep_orphans(&tx)?;
            }
            tx.commit().db()?;
            Ok(n as u64)
        })
        .await
    }
}

/// 清理孤儿行（LIB-04）：没有任何文件的曲目、没有曲目的专辑、没有曲目 / 专辑的艺人。
///
/// `track_file` / `track_artist` / `album_artist` / `track_genre` 都是 `ON DELETE CASCADE`，
/// 所以删掉 `track` / `album` / `artist` 时关联表会自动收缩；搜索索引是 fts5 虚表，
/// 需要手动按 `ref_id` 删，否则会留下指向不存在的行、搜索时 JOIN 掉但 `MATCH` 仍然命中。
/// 曲目身份变了（同一个文件，标签改了，uid 跟着变）时，把旧曲目上的用户数据
/// 挪到新曲目：喜欢 / 评分 / 播放次数、播放记录、歌单条目（按 uid 引用），
/// 以及挂在本机曲目 ID 上的手工标签、覆盖层、钉的封面、歌词、离线下载。
/// 新曲目已经有的数据优先，旧的只补空缺。
pub(crate) fn carry_over_user_data(tx: &Transaction<'_>, old_id: i64, new_id: i64) -> Result<()> {
    let uid_of = |id: i64| -> Result<String> {
        tx.query_row("SELECT uid FROM track WHERE id = ?1", params![id], |r| {
            r.get(0)
        })
        .db()
    };
    let old_uid = uid_of(old_id)?;
    let new_uid = uid_of(new_id)?;

    if old_uid != new_uid {
        // user_state：新 uid 没有记录就整行改名，有就合并。
        tx.execute(
            "INSERT INTO user_state (track_uid, loved, rating, play_count, last_played, updated_hlc)
             SELECT ?2, loved, rating, play_count, last_played, updated_hlc
               FROM user_state WHERE track_uid = ?1
             ON CONFLICT (track_uid) DO UPDATE SET
               loved = MAX(user_state.loved, excluded.loved),
               rating = COALESCE(user_state.rating, excluded.rating),
               play_count = user_state.play_count + excluded.play_count,
               last_played = MAX(COALESCE(user_state.last_played, 0),
                                 COALESCE(excluded.last_played, 0))",
            params![old_uid, new_uid],
        )
        .db()?;
        tx.execute(
            "DELETE FROM user_state WHERE track_uid = ?1",
            params![old_uid],
        )
        .db()?;
        tx.execute(
            "UPDATE play_event SET track_uid = ?2 WHERE track_uid = ?1",
            params![old_uid, new_uid],
        )
        .db()?;
        tx.execute(
            "UPDATE playlist_item SET track_uid = ?2 WHERE track_uid = ?1",
            params![old_uid, new_uid],
        )
        .db()?;
    }

    tx.execute(
        "UPDATE track SET
           overlay_json = COALESCE(overlay_json,
             (SELECT overlay_json FROM track WHERE id = ?1)),
           tag_overrides_json = COALESCE(tag_overrides_json,
             (SELECT tag_overrides_json FROM track WHERE id = ?1)),
           artwork_id = COALESCE(artwork_id,
             (SELECT artwork_id FROM track WHERE id = ?1))
         WHERE id = ?2",
        params![old_id, new_id],
    )
    .db()?;
    tx.execute(
        "UPDATE lyrics SET track_id = ?2
          WHERE track_id = ?1
            AND NOT EXISTS (SELECT 1 FROM lyrics WHERE track_id = ?2)",
        params![old_id, new_id],
    )
    .db()?;
    tx.execute(
        "UPDATE OR IGNORE offline_download SET track_id = ?2 WHERE track_id = ?1",
        params![old_id, new_id],
    )
    .db()?;
    Ok(())
}

pub(crate) fn sweep_orphans(tx: &Transaction<'_>) -> Result<()> {
    // 顺序很重要：先删实体，再清索引，否则索引里还会指向刚被删掉的行。
    tx.execute(
        "DELETE FROM track WHERE id NOT IN (SELECT track_id FROM track_file)",
        [],
    )
    .db()?;
    // playlist_item 按 track_uid 引用、没有外键；被删掉的曲目在歌单里要显示占位（PL-05），
    // 所以这里故意不动 playlist_item。
    tx.execute(
        "DELETE FROM album
         WHERE id NOT IN (SELECT album_id FROM track WHERE album_id IS NOT NULL)",
        [],
    )
    .db()?;
    tx.execute(
        "DELETE FROM artist
         WHERE id NOT IN (SELECT artist_id FROM track_artist)
           AND id NOT IN (SELECT artist_id FROM album_artist)",
        [],
    )
    .db()?;
    // 按 rowid 编码（ref_id * 4 + 类型码）判断，不读 UNINDEXED 列；整表只扫一遍 rowid。
    tx.execute(
        "DELETE FROM search_index
         WHERE (rowid % 4 = 1 AND rowid / 4 NOT IN (SELECT id FROM track))
            OR (rowid % 4 = 2 AND rowid / 4 NOT IN (SELECT id FROM album))
            OR (rowid % 4 = 3 AND rowid / 4 NOT IN (SELECT id FROM artist))",
        [],
    )
    .db()?;
    Ok(())
}

/// 返回 `true` 表示新增，`false` 表示更新。
/// [`upsert_one`] 的结果。
struct UpsertOutcome {
    /// 这个文件第一次入库。
    is_new: bool,
    /// 文件原来挂在另一首曲目上（标签变了，曲目身份跟着变），已经解开旧的关联。
    relinked: bool,
}

fn upsert_one(tx: &Transaction<'_>, f: &ScannedFile) -> Result<UpsertOutcome> {
    let now = now_ms();
    let t = &f.tags;
    let audio_json = t
        .audio
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(json_err)?;

    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM file WHERE source_id = ?1 AND path = ?2",
            params![f.source_id.0, f.path],
            |r| r.get(0),
        )
        .optional()
        .db()?;
    let is_new = existing.is_none();

    let file_id: i64 = tx
        .query_row(
            "INSERT INTO file (source_id, path, size, mtime_ms, scan_state, audio_json, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, 'tagged', ?5, ?6)
             ON CONFLICT (source_id, path) DO UPDATE SET
               size = excluded.size, mtime_ms = excluded.mtime_ms, scan_state = 'tagged',
               scan_error = NULL, audio_json = excluded.audio_json, last_seen_at = excluded.last_seen_at
             RETURNING id",
            params![f.source_id.0, f.path, f.size as i64, f.mtime_ms, audio_json, now],
            |r| r.get(0),
        )
        .db()?;

    let artist_line = t.artists.join(" / ");
    let album_artist_line = display_album_artist(&t.album_artists, &artist_line);
    let group_key = album_group_key(f.source_id, &f.path);

    let album_id = match &t.album {
        Some(title) if !title.trim().is_empty() => {
            Some(upsert_album(tx, &group_key, title, &album_artist_line, t.year, now)?)
        }
        _ => None,
    };

    let uid = match &t.mbid_recording {
        Some(mbid) => TrackUid::from_mbid(mbid),
        None => TrackUid::from_metadata(
            &artist_line,
            &t.title,
            t.album.as_deref().unwrap_or(""),
            t.duration_ms,
        ),
    };
    let replaygain_json = serde_json::to_string(&t.replaygain).map_err(json_err)?;
    let quality_badge = t.audio.as_ref().map(AudioProps::quality_badge);

    let track_id: i64 = tx
        .query_row(
            "INSERT INTO track (uid, title, title_sort_key, artist_line, album_id, track_no, disc_no,
                                year, duration_ms, mbid_recording, replaygain_json, quality_badge,
                                composer, work, movement, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)
             ON CONFLICT (uid) DO UPDATE SET
               title = excluded.title, title_sort_key = excluded.title_sort_key,
               artist_line = excluded.artist_line, album_id = excluded.album_id,
               track_no = excluded.track_no, disc_no = excluded.disc_no, year = excluded.year,
               duration_ms = excluded.duration_ms, replaygain_json = excluded.replaygain_json,
               quality_badge = excluded.quality_badge,
               composer = COALESCE(excluded.composer, track.composer),
               work = COALESCE(excluded.work, track.work),
               movement = COALESCE(excluded.movement, track.movement),
               updated_at = excluded.updated_at
             RETURNING id",
            params![
                uid.0,
                t.title,
                sort_key(&t.title),
                artist_line,
                album_id,
                t.track_no,
                t.disc_no,
                t.year,
                t.duration_ms as i64,
                t.mbid_recording,
                replaygain_json,
                quality_badge,
                t.composer,
                t.work,
                t.movement,
                now
            ],
            |r| r.get(0),
        )
        .db()?;

    // SRC-13：quality_score 按编码 / 位深 / 采样率 / 码率打分，统一资料库选源时按它排序。
    // 同一首歌在同一源上换了文件（file_id 变了）时会新增一行，旧行随 file 级联删除。
    let score = quality_score(t.audio.as_ref());
    tx.execute(
        "INSERT INTO track_file (track_id, file_id, source_id, external_id, quality_score)
         VALUES (?1, ?2, ?3, '', ?4)
         ON CONFLICT (track_id, source_id, file_id, external_id)
         DO UPDATE SET quality_score = excluded.quality_score",
        params![track_id, file_id, f.source_id.0, score],
    )
    .db()?;
    // 一个文件只对应一首曲目：标签变了（曲目身份跟着变）时解开旧曲目，
    // 否则旧曲目会和新曲目一起留在列表里。
    let previous: Vec<i64> = {
        let mut stmt = tx
            .prepare("SELECT track_id FROM track_file WHERE file_id = ?1 AND track_id != ?2")
            .db()?;
        let rows = stmt
            .query_map(params![file_id, track_id], |r| r.get(0))
            .db()?;
        rows.collect::<rusqlite::Result<_>>().db()?
    };
    let relinked = tx
        .execute(
            "DELETE FROM track_file WHERE file_id = ?1 AND track_id != ?2",
            params![file_id, track_id],
        )
        .db()?
        > 0;
    for old in previous {
        let still_linked: bool = tx
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM track_file WHERE track_id = ?1)",
                params![old],
                |r| r.get(0),
            )
            .db()?;
        // 旧曲目没有别的文件了：这是同一首歌换了标签（补全了文件名兜底的标签、
        // 用户改标签写回文件……），不是两首歌。把用户数据跟过来，否则旧曲目被
        // 清理后，喜欢 / 播放次数 / 歌单条目都会悄悄丢掉。
        if !still_linked {
            carry_over_user_data(tx, old, track_id)?;
        }
    }

    for (pos, name) in t.artists.iter().enumerate() {
        let artist_id = upsert_artist(tx, name)?;
        tx.execute(
            "INSERT OR IGNORE INTO track_artist (track_id, artist_id, role, position)
             VALUES (?1, ?2, 'main', ?3)",
            params![track_id, artist_id, pos as i64],
        )
        .db()?;
        // 艺人是刚建的话，搜索索引里也要有一行（LIB-07 按艺人搜）。
        crate::browse::ensure_artist_index(tx, artist_id)?;
    }

    // 写入专辑艺人关联（LIB-06：区分专辑艺人 / 参与艺人）。
    if let Some(aid) = album_id {
        let credits = if t.album_artists.is_empty() {
            &t.artists
        } else {
            &t.album_artists
        };
        for (pos, name) in credits.iter().enumerate() {
            let artist_id = upsert_artist(tx, name)?;
            tx.execute(
                "INSERT OR IGNORE INTO album_artist (album_id, artist_id, position)
                 VALUES (?1, ?2, ?3)",
                params![aid, artist_id, pos as i64],
            )
            .db()?;
            crate::browse::ensure_artist_index(tx, artist_id)?;
        }
    }

    // 专辑是刚建的话补上索引行（专辑行只含标题 + 艺人，入库不会改它们）。
    crate::browse::ensure_album_index(tx, album_id)?;

    // 流派（LIB-06：按流派浏览）。
    tx.execute(
        "DELETE FROM track_genre WHERE track_id = ?1",
        params![track_id],
    )
    .db()?;
    for name in &t.genres {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let genre_id: i64 = tx
            .query_row(
                "INSERT INTO genre (name) VALUES (?1)
                 ON CONFLICT (name) DO UPDATE SET name = genre.name
                 RETURNING id",
                params![name],
                |r| r.get(0),
            )
            .db()?;
        tx.execute(
            "INSERT OR IGNORE INTO track_genre (track_id, genre_id) VALUES (?1, ?2)",
            params![track_id, genre_id],
        )
        .db()?;
    }

    // 重新扫描会覆盖原始标签，但用户的手工覆盖层仍然优先：统一走
    // `refresh_track_index`，它会读取 overlay / tag_overrides。
    crate::browse::refresh_track_index(tx, track_id)?;

    Ok(UpsertOutcome { is_new, relinked })
}

fn upsert_artist(tx: &Transaction<'_>, name: &str) -> Result<i64> {
    tx.query_row(
        "INSERT INTO artist (name, sort_name, name_norm) VALUES (?1, ?2, ?3)
         ON CONFLICT (name_norm) DO UPDATE SET name = artist.name
         RETURNING id",
        params![name, sort_key(name), norm_key(name)],
        |r| r.get(0),
    )
    .db()
}

/// 专辑身份键：同一音源、同一目录、同一专辑名 → 同一张专辑。
/// 目录取文件相对路径的父目录，根目录为空串；远端源由 `remote.rs` 自行生成。
fn album_group_key(source_id: SourceId, path: &str) -> String {
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    format!("{}:{}", source_id.0, dir)
}

/// 专辑艺人显示文字：没有 ALBUMARTIST 标签时沿用单曲艺人（保持原有的显示与搜索语义）。
/// 专辑身份不再由它决定，见 [`album_group_key`]。
fn display_album_artist(album_artists: &[String], track_artist_line: &str) -> String {
    if album_artists.is_empty() {
        track_artist_line.to_owned()
    } else {
        album_artists.join(" / ")
    }
}

fn upsert_album(
    tx: &Transaction<'_>,
    group_key: &str,
    title: &str,
    artist_line: &str,
    year: Option<i32>,
    now: i64,
) -> Result<i64> {
    // 旧库残留的 UNIQUE (title_norm, artist_norm) 无法用 ALTER TABLE 删除，且新身份键
    // (group_key, title_norm) 允许不同目录存在同名专辑。给 artist_norm 附上分组键后缀，
    // 既不影响按艺人排序（'|' 只在同艺人时区分目录），又保证新旧约束互不冲突。
    let artist_norm = format!("{}|{}", norm_key(artist_line), group_key);
    tx.query_row(
        "INSERT INTO album (group_key, title, sort_title, title_norm, artist_line, artist_norm, year, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (group_key, title_norm) DO UPDATE SET
           year = COALESCE(album.year, excluded.year)
         RETURNING id",
        params![group_key, title, sort_key(title), norm_key(title), artist_line, artist_norm, year, now],
        |r| r.get(0),
    )
    .db()
}

fn json_err(e: serde_json::Error) -> lekis_types::LekisError {
    lekis_types::LekisError::internal(format!("json: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_util::temp_library;
    use lekis_types::{SourceConfig, SourceKind, TrackQuery, TrackSort};
    use std::collections::BTreeMap;

    fn sample(source_id: SourceId, path: &str, title: &str) -> ScannedFile {
        ScannedFile {
            source_id,
            path: path.into(),
            size: 1000,
            mtime_ms: 1,
            tags: ScannedTags {
                title: title.into(),
                artists: vec!["周杰伦".into()],
                album: Some("叶惠美".into()),
                duration_ms: 269_000,
                ..Default::default()
            },
        }
    }

    #[tokio::test]
    async fn upsert_then_list_and_search() -> Result<()> {
        let lib = temp_library("upsert")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;

        let stats = lib
            .upsert_scanned(vec![
                sample(source_id, "a/晴天.flac", "晴天"),
                sample(source_id, "a/以父之名.flac", "以父之名"),
            ])
            .await?;
        assert_eq!(
            stats,
            UpsertStats {
                added: 2,
                updated: 0
            }
        );

        let again = lib
            .upsert_scanned(vec![sample(source_id, "a/晴天.flac", "晴天")])
            .await?;
        assert_eq!(
            again,
            UpsertStats {
                added: 0,
                updated: 1
            }
        );

        let rows = lib
            .list_track_rows(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 50,
            })
            .await?;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.artist_line == "周杰伦"));

        let found = lib.search("晴天", 10).await?;
        assert_eq!(found.tracks.len(), 1);
        Ok(())
    }

    /// 同一个文件换了标签（uid 变了）：喜欢、播放次数和歌单条目跟着新曲目走，
    /// 不会因为旧曲目被清理而丢掉。
    #[tokio::test]
    async fn retagged_file_keeps_user_data() -> Result<()> {
        let lib = temp_library("retag")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;

        // 第一次扫描只拿到文件名兜底的标题。
        let mut fallback = sample(source_id, "a/01 qing tian.flac", "01 qing tian");
        fallback.tags.album = None;
        fallback.tags.duration_ms = 0;
        lib.upsert_scanned(vec![fallback]).await?;
        let old = lib
            .list_track_rows(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?;
        let old_uid = lib.get_track(old[0].id).await?.uid;
        lib.set_loved(old_uid.clone(), true).await?;
        let playlist = lib.create_playlist("mix", None).await?;
        lib.add_to_playlist(playlist, old_uid.clone(), None, None)
            .await?;

        // 重扫读到了真标签：同一个文件，新的 uid。
        lib.upsert_scanned(vec![sample(source_id, "a/01 qing tian.flac", "晴天")])
            .await?;
        let rows = lib
            .list_track_rows(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "晴天");
        let new_uid = lib.get_track(rows[0].id).await?.uid;
        assert_ne!(new_uid, old_uid);

        assert!(lib.user_state(new_uid.clone()).await?.loved);
        let items = lib.playlist_items(playlist, 0, 10).await?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item.track_uid, new_uid.0);
        assert_eq!(items[0].track.as_ref().map(|t| t.id), Some(rows[0].id));
        Ok(())
    }

    /// 同一首歌的两个文件（同一源）都能入库：track 合并成一行，track_file 各留一行。
    /// 回归：0002 的部分唯一索引曾把本地行的空 external_id 也算进去，第二次插入就会
    /// 撞上 `UNIQUE constraint failed: track_file.track_id, track_file.source_id,
    /// track_file.external_id` 并让整次扫描回滚。
    #[tokio::test]
    async fn same_track_from_two_files_is_allowed() -> Result<()> {
        let lib = temp_library("two-files")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;

        lib.upsert_scanned(vec![
            sample(source_id, "a/晴天.flac", "晴天"),
            sample(source_id, "b/晴天.flac", "晴天"),
        ])
        .await?;

        let rows = lib
            .list_track_rows(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 50,
            })
            .await?;
        assert_eq!(rows.len(), 1, "同一首歌只应有一条 track");
        Ok(())
    }

    /// `touch_files` 只刷新 `last_seen_at`：命中的行数正确，标签不变，空批次是 0。
    #[tokio::test]
    async fn touch_files_only_refreshes_last_seen() -> Result<()> {
        let lib = temp_library("touch")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;
        lib.upsert_scanned(vec![
            sample(source_id, "a/one.flac", "一"),
            sample(source_id, "a/two.flac", "二"),
        ])
        .await?;

        assert_eq!(lib.touch_files(source_id, Vec::new()).await?, 0);

        let touched = lib
            .touch_files(
                source_id,
                vec![
                    ("a/one.flac".into(), 1000, 1),
                    ("a/two.flac".into(), 1000, 1),
                    ("a/missing.flac".into(), 1, 1),
                ],
            )
            .await?;
        assert_eq!(touched, 2, "缺失的文件不算命中");

        // 标签没被动过：列表里还是原来的两个标题。
        let rows = lib
            .list_track_rows(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 50,
            })
            .await?;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.title == "一"));
        assert!(rows.iter().any(|r| r.title == "二"));

        // touch 之后立刻 remove_unseen_files(旧时间戳) 不会删掉它们。
        assert_eq!(lib.remove_unseen_files(source_id, 0).await?, 0);
        Ok(())
    }

    /// `scannable_files` 把曲目标签拼回 `ScannedFile`（写共享索引用）。
    #[tokio::test]
    async fn scannable_files_roundtrips_tags() -> Result<()> {
        let lib = temp_library("scannable")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;
        lib.upsert_scanned(vec![
            sample(source_id, "a/晴天.flac", "晴天"),
            sample(source_id, "b/以父之名.flac", "以父之名"),
        ])
        .await?;

        let files = lib.scannable_files(source_id).await?;
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "a/晴天.flac");
        assert_eq!(files[0].source_id, source_id);
        assert_eq!(files[0].size, 1000);
        assert_eq!(files[0].mtime_ms, 1);
        assert_eq!(files[0].tags.title, "晴天");
        assert_eq!(files[0].tags.artists, vec!["周杰伦".to_string()]);
        assert_eq!(files[0].tags.album.as_deref(), Some("叶惠美"));
        assert_eq!(files[0].tags.duration_ms, 269_000);
        assert_eq!(files[1].path, "b/以父之名.flac");

        // 别的音源的文件不会混进来。
        let other = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Other".into(),
                addresses: vec!["/other".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;
        assert!(lib.scannable_files(other).await?.is_empty());
        Ok(())
    }

    /// 无 ALBUMARTIST 的合辑曲目（每首艺人不同），不应被拆成「一首歌一张专辑」。
    fn compilation_track(
        source_id: SourceId,
        path: &str,
        title: &str,
        artist: &str,
        album: &str,
    ) -> ScannedFile {
        let mut file = sample(source_id, path, title);
        file.tags.artists = vec![artist.into()];
        file.tags.album = Some(album.into());
        file.tags.album_artists.clear();
        file
    }

    #[tokio::test]
    async fn album_identity_groups_by_folder_and_title() -> Result<()> {
        let lib = temp_library("album-group")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;
        lib.upsert_scanned(vec![
            compilation_track(source_id, "Comp/01.mp3", "A", "Artist A", "Misc"),
            compilation_track(source_id, "Comp/02.mp3", "B", "Artist B", "Misc"),
            compilation_track(source_id, "Comp/03.mp3", "C", "Artist C", "Misc"),
            compilation_track(source_id, "Other/01.mp3", "D", "Artist D", "Misc"),
        ])
        .await?;

        let albums = lib.list_albums(TrackSort::Title, 0, 20).await?;
        assert_eq!(albums.len(), 2, "同目录同名合并，不同目录同名分开");
        assert!(albums.iter().any(|a| a.track_count == 3));
        assert!(albums.iter().any(|a| a.track_count == 1));
        Ok(())
    }

    /// 真专辑里少数曲目带 feat. / 显式 ALBUMARTIST，其余没有 → 仍应是同一张专辑。
    #[tokio::test]
    async fn mixed_album_artists_stay_in_one_album() -> Result<()> {
        let lib = temp_library("album-artist-upgrade")?;
        let source_id = lib
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec!["/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: BTreeMap::new(),
                enabled: true,
            })
            .await?;
        let mut first = compilation_track(source_id, "Album/01.mp3", "A", "Guest", "Real Album");
        lib.upsert_scanned(vec![first.clone()]).await?;
        first.tags.title = "B".into();
        first.tags.artists = vec!["Main Artist".into()];
        first.tags.album_artists = vec!["Main Artist".into()];
        first.path = "Album/02.mp3".into();
        lib.upsert_scanned(vec![first]).await?;

        let albums = lib.list_albums(TrackSort::Title, 0, 20).await?;
        assert_eq!(albums.len(), 1, "专辑艺人标注不一致不应拆成两张");
        assert_eq!(albums[0].track_count, 2);
        Ok(())
    }
}
