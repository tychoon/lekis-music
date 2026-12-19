use super::*;
use crate::services::playback::queue_from_rows;
use std::sync::Mutex;

struct Collect(Mutex<Vec<CoreEvent>>);
impl EventListener for Collect {
    fn on_event(&self, event: CoreEvent) {
        if let Ok(mut v) = self.0.lock() {
            v.push(event);
        }
    }
}

#[test]
fn queue_from_rows_skips_placeholders_and_maps_start() {
    let rows = vec![Some(TrackId(1)), None, Some(TrackId(3)), Some(TrackId(4))];
    assert_eq!(
        queue_from_rows(rows.clone(), 0),
        Some((vec![TrackId(1), TrackId(3), TrackId(4)], 0))
    );
    // 起始行是占位：从它后面第一首开始。
    assert_eq!(queue_from_rows(rows.clone(), 1).map(|q| q.1), Some(1));
    assert_eq!(queue_from_rows(rows.clone(), 3).map(|q| q.1), Some(2));
    // 越界钳到最后一行。
    assert_eq!(queue_from_rows(rows, 99).map(|q| q.1), Some(2));
    assert_eq!(queue_from_rows(vec![None, None], 0), None);
    assert_eq!(queue_from_rows(vec![], 0), None);
    // 最后一行是占位：退到最后一首可播放的。
    assert_eq!(
        queue_from_rows(vec![Some(TrackId(1)), None], 1).map(|q| q.1),
        Some(0)
    );
}

#[test]
fn end_to_end_scan_of_local_folder() -> Result<()> {
    let root = std::env::temp_dir().join(format!("lekis-core-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let music = root.join("music/周杰伦/叶惠美");
    std::fs::create_dir_all(&music)?;
    std::fs::write(music.join("03. 晴天.flac"), b"not really flac")?;

    let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
    let events = Arc::new(Collect(Mutex::new(Vec::new())));
    core.add_listener(events.clone());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let source = core
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec![root.join("music").to_string_lossy().into_owned()],
                root_path: String::new(),
                credential_ref: None,
                options: Default::default(),
                enabled: true,
            })
            .await?;
        core.start_scan(source).await?;
        // 等待后台扫描完成。
        for _ in 0..100 {
            if core
                .list_tracks(TrackQuery {
                    sort: TrackSort::Title,
                    offset: 0,
                    limit: 10,
                })
                .await?
                .len()
                == 1
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let rows = core
            .list_tracks(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "晴天");

        core.play_tracks(vec![rows[0].id], 0)?;
        // 并行跑整个测试套件时引擎任务可能晚几百毫秒才被调度；不要用固定睡眠。
        for _ in 0..100 {
            if core.playback_snapshot().track_id == Some(rows[0].id) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(core.playback_snapshot().track_id, Some(rows[0].id));
        Ok::<_, LekisError>(())
    })?;

    let seen = events.0.lock().map(|v| v.clone()).unwrap_or_default();
    assert!(seen
        .iter()
        .any(|e| matches!(e, CoreEvent::ScanFinished { added: 1, .. })));
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 建一个带若干本地"音频"文件的核心，扫描完返回（核心、根目录、音源 ID、事件收集器）。
fn core_with_local_tracks(
    name: &str,
    files: &[&str],
) -> Result<(
    LekisCore,
    std::path::PathBuf,
    SourceId,
    Arc<Collect>,
    tokio::runtime::Runtime,
)> {
    let root = std::env::temp_dir().join(format!("lekis-core-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let music = root.join("music");
    std::fs::create_dir_all(&music)?;
    for f in files {
        std::fs::write(music.join(f), b"not really audio")?;
    }
    let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
    let events = Arc::new(Collect(Mutex::new(Vec::new())));
    core.add_listener(events.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let expected = files.len();
    let source = rt.block_on(async {
        let source = core
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Music".into(),
                addresses: vec![music.to_string_lossy().into_owned()],
                root_path: String::new(),
                credential_ref: None,
                options: Default::default(),
                enabled: true,
            })
            .await?;
        core.start_scan(source).await?;
        for _ in 0..200 {
            if core.count_tracks().await? as usize == expected {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(core.count_tracks().await? as usize, expected);
        // 等初始扫描真正结束（ScanFinished 在 mark_scanned 之后发出），
        // 否则并行测试里后续操作可能被仍在跑的首次扫描覆盖。
        for _ in 0..400 {
            if seen(&events).iter().any(
                |e| matches!(e, CoreEvent::ScanFinished { source_id, .. } if *source_id == source),
            ) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        Ok::<_, LekisError>(source)
    })?;
    Ok((core, root, source, events, rt))
}

#[test]
fn jellyfin_lyrics_flow_retries_without_duplicate_versions() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (core, root, _, _, rt) = core_with_local_tracks("jellyfin-lyrics", &["one.flac"])?;
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move {
            for request_index in 0..4 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let n = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
                assert!(request.starts_with("get /audio/song/lyrics "));
                assert!(request.contains("x-emby-token: test-token"));
                if request_index == 3 {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    break;
                }
                let body = r#"{"Lyrics":[{"Start":10000000,"Text":"server lyric"}]}"#;
                let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        core.set_credential("lyrics-test".into(), "test-token".into()).await?;
        let source = core.services.library.add_source(SourceConfig {
            id: None, kind: SourceKind::Jellyfin, name: "Server".into(),
            addresses: vec![format!("http://{address}")], root_path: String::new(),
            credential_ref: Some("lyrics-test".into()), options: Default::default(), enabled: true,
        }).await?;
        let track = core.list_tracks(TrackQuery { sort: TrackSort::Title, offset: 0, limit: 10 }).await?[0].id;
        core.services.library.write(move |conn| {
            conn.execute("INSERT INTO track_file (track_id, file_id, source_id, external_id, quality_score) VALUES (?1, NULL, ?2, 'song', 100)", (track.0, source.0)).map_err(|e| LekisError::internal(e.to_string()))?;
            Ok(())
        }).await?;
        let found = core.lyrics(track).await?.unwrap();
        assert_eq!(found.content, "[00:01.000]server lyric");
        core.retry_lyrics(track).await?;
        core.retry_lyrics(track).await?;
        assert_eq!(core.services.library.list_lyrics(track).await?.len(), 1);
        core.services.library.write(move |conn| {
            conn.execute("DELETE FROM lyrics WHERE track_id = ?1", [track.0]).map_err(|e| LekisError::internal(e.to_string()))?;
            Ok(())
        }).await?;
        let plugin = root.join("lyrics-plugin-fixture");
        std::fs::create_dir_all(&plugin)?;
        std::fs::write(plugin.join("plugin.json"), r#"{"id":"dev.lekis.test.timeoutlyrics","name":"Lyrics","version":"1.0.0","apiVersion":"1.0","minAppVersion":"0.1.0","runtime":"js","entry":"index.js","kinds":["lyrics"],"permissions":{}}"#)?;
        std::fs::write(plugin.join("index.js"), "export function lyrics() { return {format:'lrc', content:'[00:01.00]fallback', confidence:1}; }")?;
        core.services.plugins.install(&plugin).await?;
        // Let the slower general providers run only within this bound; the
        // plugin candidate must already be stored after the server deadline.
        let _ = tokio::time::timeout(std::time::Duration::from_millis(4500), core.lyrics(track)).await;
        let versions = core.services.library.list_lyrics(track).await?;
        assert!(versions.iter().any(|row| row.lyrics.content == "[00:01.00]fallback"));
        server.abort();
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}

/// 旧版把 GBK/Big5 侧车按 UTF-8 有损解码后写进了 `lyrics` 表：
/// 升级后读取这首歌时应自动清掉坏缓存并按修复后的编码重读侧车。
#[test]
fn heals_garbled_gbk_sidecar_cache() -> Result<()> {
    let (core, root, _, _, rt) = core_with_local_tracks("lyrics-encoding", &["游车河.flac"])?;
    let text = "[ti:游车河]\n[00:00.93]細個嘅老友到晒 個個都肚腩大\n";
    let (encoded, _, _) = encoding_rs::GB18030.encode(text);
    std::fs::write(root.join("music/游车河.lrc"), &*encoded)?;

    rt.block_on(async {
        let rows = core
            .list_tracks(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?;
        let id = rows[0].id;
        core.services
            .library
            .save_lyrics(
                id,
                Lyrics {
                    source: "sidecar".into(),
                    content: "[00:00.93]\u{fffd}\u{fffd}\u{fffd}".into(),
                    format: LyricsFormat::Lrc,
                    confidence: 1.0,
                    offset_ms: 0,
                },
            )
            .await?;

        let fixed = core.lyrics(id).await?.expect("歌词应被重新读取");
        assert!(!fixed.content.contains('\u{fffd}'), "实际: {}", fixed.content);
        assert!(
            fixed.content.contains("細個嘅老友到晒"),
            "实际: {}",
            fixed.content
        );
        let active = core
            .services
            .library
            .active_lyrics(id)
            .await?
            .expect("缓存应已更新");
        assert_eq!(active.content, fixed.content);
        Ok::<_, LekisError>(())
    })?;

    drop(core);
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}

#[test]
fn lyrics_public_manual_override_and_cross_track_activation() -> Result<()> {
    let (core, root, _, _, rt) =
        core_with_local_tracks("lyrics-public", &["one.flac", "two.flac"])?;
    rt.block_on(async {
        let rows = core
            .list_tracks(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?;
        let make = |source: &str, content: &str| Lyrics {
            source: source.into(),
            content: content.into(),
            format: LyricsFormat::Plain,
            confidence: 1.0,
            offset_ms: 0,
        };
        let embedded = core
            .services
            .library
            .save_lyrics(rows[0].id, make("embedded", "Embedded fixture"))
            .await?;
        core.activate_lyrics(rows[0].id, embedded).await?;
        let manual = core
            .set_lyrics(rows[0].id, make("manual", "Manual fixture"))
            .await?;
        assert_eq!(
            core.services
                .library
                .active_lyrics(rows[0].id)
                .await?
                .map(|lyrics| lyrics.content),
            Some("Manual fixture".into())
        );
        core.activate_lyrics(rows[0].id, embedded).await?;
        assert_eq!(
            core.services
                .library
                .active_lyrics(rows[0].id)
                .await?
                .map(|lyrics| lyrics.source),
            Some("embedded".into())
        );
        assert_eq!(
            core.activate_lyrics(rows[1].id, manual)
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        assert!(core
            .services
            .library
            .active_lyrics(rows[1].id)
            .await?
            .is_none());
        core.activate_lyrics(rows[0].id, manual).await?;
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(root);
    Ok(())
}

fn seen(events: &Collect) -> Vec<CoreEvent> {
    events.0.lock().map(|v| v.clone()).unwrap_or_default()
}

#[test]
fn update_test_and_remove_source() -> Result<()> {
    let (core, root, source, events, rt) =
        core_with_local_tracks("sources", &["01. Alpha.flac", "02. Beta.flac"])?;
    rt.block_on(async {
        let mut cfg = core.list_sources().await?.remove(0);
        // 试连：存在的目录可以列出；不存在的目录报错且不入库。
        core.test_source(cfg.clone()).await?;
        let mut broken = cfg.clone();
        broken.id = None;
        broken.addresses = vec![root.join("nope").to_string_lossy().into_owned()];
        assert!(core.test_source(broken).await.is_err());
        assert_eq!(core.list_sources().await?.len(), 1);

        cfg.name = "Renamed".into();
        core.update_source(cfg.clone()).await?;
        let infos = core.list_source_infos().await?;
        assert_eq!(infos[0].config.name, "Renamed");
        assert!(infos[0].last_scan_at.is_some());
        assert!(infos[0].last_scan_error.is_none());

        core.remove_source(source).await?;
        assert!(core.list_sources().await?.is_empty());
        assert_eq!(core.count_tracks().await?, 0);
        assert_eq!(core.count_albums().await?, 0);
        assert_eq!(core.count_artists().await?, 0);
        Ok::<_, LekisError>(())
    })?;
    assert!(seen(&events).iter().any(|e| matches!(
        e,
        CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog
        }
    )));
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn scan_failure_is_persisted_and_reported() -> Result<()> {
    let (core, root, source, events, rt) = core_with_local_tracks("scanfail", &["a.flac"])?;
    // 把音源目录删掉，再扫：要么同步返回错误，要么后台推 ScanFailed；两种情况都要落库。
    std::fs::remove_dir_all(root.join("music"))?;
    rt.block_on(async {
        let started = core.start_scan(source).await;
        // 整个套件并行跑时后台扫描任务可能被 CPU 抢占；给足 30 秒。
        for _ in 0..1200 {
            let info = core.list_source_infos().await?.remove(0);
            if info.last_scan_error.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let info = core.list_source_infos().await?.remove(0);
        assert!(info.last_scan_error.is_some(), "failure must be persisted");
        assert!(info.last_scan_error_code.is_some());
        if started.is_ok() {
            assert!(seen(&events).iter().any(
                |e| matches!(e, CoreEvent::ScanFailed { source_id, .. } if *source_id == source)
            ));
        }
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn browse_and_share_listing_reject_unsupported_input() -> Result<()> {
    let root = std::env::temp_dir().join(format!("lekis-core-browse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let config = |kind: SourceKind, address: &str| SourceConfig {
        id: None,
        kind,
        name: "draft".into(),
        addresses: vec![address.into()],
        root_path: String::new(),
        credential_ref: None,
        options: Default::default(),
        enabled: true,
    };
    rt.block_on(async {
        let err = core
            .browse_source(config(SourceKind::Local, "C:/Music"), String::new())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unsupported);
        let err = core
            .browse_source(config(SourceKind::Smb, "smb://nas/music"), "a/../..".into())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        let err = core
            .list_shares(config(SourceKind::WebDav, "http://nas"))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Unsupported);
        let err = core
            .list_shares(config(SourceKind::Smb, "http://nas"))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn credentials_are_stored_by_reference() -> Result<()> {
    let root = std::env::temp_dir().join(format!("lekis-core-creds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        assert!(!core.has_credential("lekis.source.nas"));
        core.set_credential("lekis.source.nas".into(), "hunter2".into())
            .await?;
        assert!(core.has_credential("lekis.source.nas"));
        core.delete_credential("lekis.source.nas".into()).await?;
        assert!(!core.has_credential("lekis.source.nas"));
        assert_eq!(
            core.set_credential(" ".into(), "x".into())
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn embedded_source_credentials_are_migrated_out_of_the_database() -> Result<()> {
    let root = std::env::temp_dir().join(format!("lekis-core-cred-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let platform = PlatformServices::in_memory();
    let credentials = platform.credentials.clone();
    let core = LekisCore::new(CoreConfig::for_tests(&root), platform)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let smb_secret = "smb-secret-7jw";
        let mut smb_options = std::collections::BTreeMap::new();
        smb_options.insert("username".to_string(), "ao".to_string());
        let smb = core
            .services
            .library
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Smb,
                name: "nas".into(),
                addresses: vec![format!("smb://ao:{smb_secret}@nas/music")],
                root_path: String::new(),
                credential_ref: None,
                options: smb_options,
                enabled: true,
            })
            .await?;
        let mut plex_options = std::collections::BTreeMap::new();
        plex_options.insert("token".to_string(), "plex-secret-7jw".to_string());
        let plex = core
            .services
            .library
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Plex,
                name: "plex".into(),
                addresses: vec!["http://plex:32400".into()],
                root_path: String::new(),
                credential_ref: None,
                options: plex_options,
                enabled: true,
            })
            .await?;

        let sources = core.list_sources().await?;
        let smb_cfg = sources
            .iter()
            .find(|s| s.id == Some(smb))
            .expect("smb source must exist");
        let plex_cfg = sources
            .iter()
            .find(|s| s.id == Some(plex))
            .expect("plex source must exist");
        assert!(!smb_cfg.addresses[0].contains("smb-secret-7jw"));
        assert_eq!(smb_cfg.addresses[0], "smb://ao@nas/music");
        assert_eq!(
            smb_cfg.options.get("username").map(String::as_str),
            Some("ao")
        );
        let smb_ref = smb_cfg.credential_ref.as_deref().expect("smb ref");
        assert_eq!(credentials.get(smb_ref).as_deref(), Some("smb-secret-7jw"));
        assert!(!plex_cfg.options.contains_key("token"));
        let plex_ref = plex_cfg.credential_ref.as_deref().expect("plex ref");
        assert_eq!(
            credentials.get(plex_ref).as_deref(),
            Some("plex-secret-7jw")
        );

        // 第二次读取不会再次迁移，也不会改坏已经干净的配置。
        let again = core.list_sources().await?;
        assert_eq!(again.len(), 2);

        // SFTP 私钥文件的 passphrase 写在地址查询参数里：搬进凭据库，地址保留 key=。
        let sftp = core
            .services
            .library
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Sftp,
                name: "box".into(),
                addresses: vec![
                    "sftp://ao@box:2200/music?key=%2Fk%2Fid_ed25519&key_passphrase=pp-7jw".into(),
                ],
                root_path: String::new(),
                credential_ref: None,
                options: Default::default(),
                enabled: true,
            })
            .await?;
        let sources = core.list_sources().await?;
        let sftp_cfg = sources.iter().find(|s| s.id == Some(sftp)).expect("sftp");
        assert!(
            !sftp_cfg.addresses[0].contains("pp-7jw"),
            "{}",
            sftp_cfg.addresses[0]
        );
        assert!(sftp_cfg.addresses[0].contains("key="));
        let sftp_ref = sftp_cfg.credential_ref.as_deref().expect("sftp ref");
        assert_eq!(credentials.get(sftp_ref).as_deref(), Some("pp-7jw"));

        // 新保存的音源不能把秘密写进地址。
        let err = core
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Sftp,
                name: "typed".into(),
                addresses: vec!["sftp://ao:hunter2@box/music".into()],
                root_path: String::new(),
                credential_ref: None,
                options: Default::default(),
                enabled: true,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn user_picked_image_becomes_the_album_and_track_cover() -> Result<()> {
    let (core, root, _source, _events, rt) =
        core_with_local_tracks("user-artwork", &["01. A.flac", "02. B.flac"])?;
    rt.block_on(async {
        let track = core.get_track(TrackId(1)).await?;
        let album = track.album_id;
        let mut png = Vec::new();
        image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 40]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| LekisError::internal(e.to_string()))?;

        let png_copy = png.clone();
        let before_track = core.artwork(track.id).await?.map(|a| a.id);
        let change = core
            .set_artwork_from_image(png, vec![track.id], album)
            .await?;
        let artwork = change.artwork_id;
        let shown = core.artwork(track.id).await?.expect("track artwork");
        assert_eq!(shown.id, artwork);
        assert_eq!(shown.source, "user");
        if let Some(album) = album {
            let album_art = core.album_artwork(album).await?.expect("album artwork");
            assert_eq!(album_art.id, artwork);
        }
        let path = core.artwork_path(shown.hash.clone(), 256);
        assert!(std::path::Path::new(&path).exists(), "{path}");

        // 不是图片 / 空：明确报错，不改任何东西。
        assert!(core
            .set_artwork_from_image(b"nope".to_vec(), vec![track.id], None)
            .await
            .is_err());
        assert!(core
            .set_artwork_from_image(Vec::new(), vec![track.id], None)
            .await
            .is_err());
        assert_eq!(core.artwork(track.id).await?.map(|a| a.id), Some(artwork));

        // 撤销：回到换之前。
        core.restore_artwork(change).await?;
        assert_eq!(core.artwork(track.id).await?.map(|a| a.id), before_track);

        // 歌单封面：同一张图按内容去重，拿到同一个封面 ID。
        let imported = core.import_artwork(png_copy).await?;
        assert_eq!(imported, artwork);
        assert!(core.import_artwork(Vec::new()).await.is_err());
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn play_context_queues_the_whole_library_and_queue_is_editable() -> Result<()> {
    let (core, root, _source, events, rt) = core_with_local_tracks(
        "context",
        &["01. A.flac", "02. B.flac", "03. C.flac", "04. D.flac"],
    )?;
    rt.block_on(async {
        let n = core
            .play_context(TrackContext::Library(TrackSort::Title), 2)
            .await?;
        assert_eq!(n, 4);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let snap = core.playback_snapshot();
        assert_eq!(snap.queue_len, 4);
        assert_eq!(snap.queue_index, Some(2));
        let items = core.queue_items(0, 10).await?;
        let titles: Vec<&str> = items.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, vec!["A", "B", "C", "D"]);

        core.queue_move(3, 0)?;
        core.queue_remove(1)?; // 删掉 A
        core.play_next(vec![items[0].id])?;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let titles: Vec<String> = core
            .queue_items(0, 10)
            .await?
            .into_iter()
            .map(|r| r.title)
            .collect();
        assert_eq!(titles, vec!["D", "B", "C", "A"]);
        assert_eq!(core.playback_snapshot().queue_index, Some(2));

        core.set_repeat(RepeatMode::All)?;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(core.playback_snapshot().repeat, RepeatMode::All);

        // 记一次播放后出现在"最近播放"里。
        core.record_play(items[1].id, 30_000).await?;
        let recent = core.recently_played(10).await?;
        assert_eq!(recent.first().map(|r| r.id), Some(items[1].id));
        let (_, state) = core.get_track_with_state(items[1].id).await?;
        assert_eq!(state.play_count, 1);
        Ok::<_, LekisError>(())
    })?;
    let seen = seen(&events);
    assert!(seen.iter().any(|e| matches!(
        e,
        CoreEvent::PlaybackOptionsChanged {
            repeat: RepeatMode::All,
            ..
        }
    )));
    assert!(seen
        .iter()
        .any(|e| matches!(e, CoreEvent::QueueChanged { length: 4, .. })));
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn playback_session_roundtrip_restores_paused() -> Result<()> {
    let (core, root, _source, _events, rt) =
        core_with_local_tracks("session", &["01. A.flac", "02. B.flac"])?;
    rt.block_on(async {
        let rows = core
            .list_tracks(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?;
        let ids: Vec<TrackId> = rows.iter().map(|r| r.id).collect();
        core.play_tracks(ids.clone(), 0)?;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        core.set_repeat(RepeatMode::All)?;
        core.set_shuffle(ShuffleMode::Random)?;
        core.set_volume(0.4)?;
        core.seek(5_000)?;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;

        core.save_playback_state().await?;
        let saved = core.playback_state().await?.expect("saved session");
        assert_eq!(saved.queue, ids);
        assert_eq!(saved.current_index, 0);
        assert_eq!(saved.repeat, RepeatMode::All);
        assert_eq!(saved.shuffle, ShuffleMode::Random);
        assert!((saved.volume - 0.4).abs() < 1e-6);

        // 清空引擎里的队列，模拟一次冷启动。
        core.queue_remove(0)?;
        core.queue_remove(0)?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(core.playback_snapshot().queue_len, 0);

        assert!(core.restore_playback_state().await?);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let snap = core.playback_snapshot();
        assert_eq!(snap.queue_len, 2);
        assert_eq!(snap.queue_index, Some(0));
        assert_eq!(snap.track_id, Some(ids[0]));
        assert_eq!(snap.position_ms, 5_000);
        assert_eq!(snap.repeat, RepeatMode::All);
        assert_eq!(snap.shuffle, ShuffleMode::Random);
        assert!((snap.volume - 0.4).abs() < 1e-6);
        // 恢复出来的会话是暂停的，不会自动播放。
        assert_ne!(snap.state, PlaybackState::Playing);

        core.clear_playback_state().await?;
        assert_eq!(core.playback_state().await?, None);
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn gapless_and_replaygain_settings_take_effect() -> Result<()> {
    let root = std::env::temp_dir().join(format!("lekis-core-settings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    {
        let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert!(core.playback_snapshot().gapless);
            assert!(core.services.crossfade.gapless(), "默认开启无缝播放");
            core.set_setting(settings::GAPLESS.into(), "false".into())
                .await?;
            core.set_setting(settings::REPLAYGAIN.into(), "album".into())
                .await?;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert!(!core.playback_snapshot().gapless);
            // 解码线程读的共享开关也要跟着变（正在播的会话不用重开就生效）。
            assert!(!core.services.crossfade.gapless());
            assert_eq!(
                core.services.resolver.replaygain_mode(),
                resolver::ReplayGainMode::Album
            );
            Ok::<_, LekisError>(())
        })?;
    }
    // 重启后从数据库读回来。
    let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        for _ in 0..400 {
            if !core.playback_snapshot().gapless
                && core.services.resolver.replaygain_mode() == resolver::ReplayGainMode::Album
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    });
    assert!(!core.playback_snapshot().gapless);
    assert!(!core.services.crossfade.gapless());
    assert_eq!(
        core.services.resolver.replaygain_mode(),
        resolver::ReplayGainMode::Album
    );
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// PLY-04：设置写入资料库、立即进入播放控制句柄，重启后还能读回来。
#[test]
fn equalizer_settings_persist_and_apply_immediately() -> Result<()> {
    let root = std::env::temp_dir().join(format!("lekis-core-eq-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let saved = EqualizerSettings {
        enabled: true,
        preamp_db: 99.0,
        bands_db: vec![-99.0, 99.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        preset: Some("sennheiser-hd-600".into()),
    };
    {
        let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        rt.block_on(async {
            // 等启动任务读完全部设置，避免和测试写入互相覆盖。
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            core.set_equalizer(saved.clone()).await?;
            let loaded = core.equalizer().await?;
            assert!(loaded.enabled);
            assert_eq!(loaded.preamp_db, 12.0);
            assert_eq!(loaded.bands_db.len(), 10);
            assert_eq!(loaded.bands_db[0], -12.0);
            assert_eq!(loaded.bands_db[1], 12.0);
            assert_eq!(loaded.bands_db[2], 3.0);
            assert_eq!(loaded.bands_db[9], 0.0);
            assert_eq!(loaded.preset.as_deref(), Some("sennheiser-hd-600"));

            // 共享控制句柄必须已经收到新参数（不需要重启播放会话）。
            let live = core.services.eq.settings();
            assert!(live.enabled);
            assert_eq!(live.preamp_db, 12.0);
            assert_eq!(live.bands_db, loaded.to_playback().bands_db);
            Ok::<_, LekisError>(())
        })?;
    }
    let core = LekisCore::new(CoreConfig::for_tests(&root), PlatformServices::in_memory())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let loaded = rt.block_on(async {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        core.equalizer().await
    })?;
    assert!(loaded.enabled);
    assert_eq!(loaded.bands_db[2], 3.0);
    assert_eq!(core.services.eq.settings().bands_db[2], 3.0);
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 起一个只会回一张 PNG 的本地 HTTP 服务。
async fn serve_png(png: Vec<u8>) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let body = png.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Ok(format!("http://{addr}/cover.png"))
}

/// OFF-01/02：本地源曲目已经在本机磁盘上，download_track 应跳过而不重复复制到离线缓存。
#[test]
fn offline_download_skips_local_track() -> Result<()> {
    let (core, root, _source, _events, rt) =
        core_with_local_tracks("offline-download", &["01. Tone.wav"])?;
    rt.block_on(async {
        let track = core
            .list_tracks(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?
            .remove(0);
        core.download_track(track.id).await?;
        assert!(core.offline_status(track.id).await?.is_none());
        let stats = core.offline_stats().await?;
        assert_eq!(stats.count, 0);
        assert_eq!(stats.bytes, 0);
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn accepting_an_artwork_candidate_applies_it() -> Result<()> {
    let (core, root, _source, events, rt) =
        core_with_local_tracks("artwork", &["01. Cover Me.flac"])?;
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
        600,
        600,
        image::Rgb([20, 90, 200]),
    ))
    .write_to(&mut png, image::ImageFormat::Png)
    .map_err(|e| LekisError::internal(e.to_string()))?;
    let png = png.into_inner();

    rt.block_on(async {
        let url = serve_png(png).await?;
        let track = core
            .list_tracks(TrackQuery {
                sort: TrackSort::Title,
                offset: 0,
                limit: 10,
            })
            .await?
            .remove(0);
        let full = core.get_track(track.id).await?;
        core.services
            .library
            .insert_enrich_candidates(vec![lekis_library::NewEnrichCandidate {
                track_id: Some(track.id),
                album_id: full.album_id,
                kind: "artwork".into(),
                payload_json: serde_json::json!({ "url": url, "width": 600, "height": 600 })
                    .to_string(),
                source: "itunes".into(),
                score: 0.7,
            }])
            .await?;
        let candidate = core.pending_candidates(10).await?.remove(0);
        core.accept_candidate(candidate.id).await?;

        let art = core
            .artwork(track.id)
            .await?
            .ok_or_else(|| LekisError::internal("artwork must be set"))?;
        assert_eq!(art.width, Some(600));
        for w in [128, 256, 512, 1024] {
            let path = core.artwork_path(art.hash.clone(), w);
            assert!(std::path::Path::new(&path).exists(), "tier {w} missing");
        }
        if let Some(album_id) = full.album_id {
            let album = core.get_album(album_id).await?;
            assert_eq!(album.artwork_hash.as_deref(), Some(art.hash.as_str()));
            let album_art = core.album_artwork(album_id).await?;
            assert_eq!(album_art.map(|a| a.hash), Some(art.hash.clone()));
        }
        assert_eq!(core.pending_candidate_count().await?, 0);
        Ok::<_, LekisError>(())
    })?;
    assert!(seen(&events).iter().any(|e| matches!(
        e,
        CoreEvent::LibraryChanged {
            scope: LibraryScope::Catalog
        }
    )));
    // 原始音频文件没被动过。
    assert_eq!(
        std::fs::read(root.join("music/01. Cover Me.flac"))?,
        b"not really audio"
    );
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn health_scan_marks_and_clears_unreadable_files() -> Result<()> {
    let (core, root, _source, _events, rt) =
        core_with_local_tracks("healthscan", &["01. Alpha.flac", "02. Beta.flac"])?;
    let missing = root.join("music/01. Alpha.flac");
    std::fs::remove_file(&missing)?;
    rt.block_on(async {
        let report = core.scan_library_health().await?;
        assert_eq!(report.sources, 1);
        assert_eq!(report.files_checked, 2);
        assert_eq!(report.unreadable, 1);
        assert_eq!(report.failed_sources, 0);
        assert_eq!(core.library_health_summary().await?.unreadable_files, 1);
        let page = core
            .library_health_page(HealthIssueKind::Unreadable, 0, 10)
            .await?;
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].path, "01. Alpha.flac");
        assert!(page[0].detail.is_some());

        // 文件回来后重新扫描，错误状态要被清掉。
        std::fs::write(&missing, b"x")?;
        let report = core.scan_library_health().await?;
        assert_eq!(report.unreadable, 0);
        assert_eq!(report.cleared, 1);
        assert_eq!(core.library_health_summary().await?.unreadable_files, 0);
        Ok::<_, LekisError>(())
    })?;
    drop(core);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn domain_service_accessors_share_core_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cfg = CoreConfig::for_tests(dir.path());
    let core = LekisCore::new(cfg, PlatformServices::in_memory())?;

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        assert!(core.sources().list_sources().await?.is_empty());
        assert_eq!(core.library().count_tracks().await?, 0);
        assert_eq!(core.playback().playback_snapshot().track_id, None);
        assert!(core.plugin_service().plugins().await?.is_empty());
        assert!(core.podcasts().subscriptions().await?.is_empty());
        assert_eq!(core.cast().connect_port(), 0);
        let _sync = core.sync();
        Ok::<_, LekisError>(())
    })
}

#[test]
fn browse_saved_source_import_items_and_direct_play_source_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let music = dir.path().join("webdav-sim");
    std::fs::create_dir_all(music.join("Jazz"))?;
    std::fs::create_dir_all(music.join("Rock"))?;
    std::fs::write(music.join("Jazz/01. Blue.flac"), b"fake audio")?;
    std::fs::write(music.join("Rock/02. Thunder.mp3"), b"fake audio")?;
    std::fs::write(music.join("root_song.flac"), b"fake audio")?;

    let core = LekisCore::new(
        CoreConfig::for_tests(dir.path()),
        PlatformServices::in_memory(),
    )?;
    let events = Arc::new(Collect(Mutex::new(Vec::new())));
    core.add_listener(events.clone());
    let rt = tokio::runtime::Runtime::new()?;

    rt.block_on(async {
        let mut options = std::collections::BTreeMap::new();
        options.insert("scan_mode".into(), "manual".into());
        options.insert("fast_scan".into(), "true".into());
        let source_id = core
            .add_source(SourceConfig {
                id: None,
                kind: SourceKind::Local,
                name: "Manual Drive".into(),
                addresses: vec![music.to_string_lossy().into_owned()],
                root_path: String::new(),
                credential_ref: None,
                options,
                enabled: true,
            })
            .await?;

        // 未扫描前即可直接浏览远端目录与音频文件，且导入标记为 false
        let root_listing = core.browse_saved_source(source_id, String::new()).await?;
        assert_eq!(root_listing.folders, vec!["Jazz", "Rock"]);
        assert_eq!(root_listing.files.len(), 1);
        assert_eq!(root_listing.files[0].path, "root_song.flac");
        assert!(!root_listing.files[0].imported);
        assert!(root_listing.imported_folders.is_empty());

        // 无需先扫描即可直接流式播放远端文件列表
        let queued = core
            .play_source_files(
                source_id,
                vec!["Jazz/01. Blue.flac".into(), "Rock/02. Thunder.mp3".into()],
                1,
            )
            .await?;
        assert_eq!(queued, 2);

        // 仅增量导入 Jazz 文件夹，不应扫入 Rock 或 root_song.flac
        core.import_source_items(source_id, vec!["Jazz".into()], vec![])
            .await?;
        for _ in 0..200 {
            if seen(&events).iter().any(|e| {
                matches!(e, CoreEvent::ScanFinished { source_id: sid, .. } if *sid == source_id)
            }) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(core.count_tracks().await?, 1);

        // 再次浏览根目录：Jazz 应标记为已入库，root_song.flac 仍未入库
        let after_listing = core.browse_saved_source(source_id, String::new()).await?;
        assert_eq!(after_listing.imported_folders, vec!["Jazz"]);
        assert!(!after_listing.files[0].imported);

        // 再追加导入单个文件 root_song.flac，不应删掉之前导入的 Jazz 曲目
        core.import_source_items(source_id, vec![], vec!["root_song.flac".into()])
            .await?;
        for _ in 0..200 {
            if core.count_tracks().await? == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(core.count_tracks().await?, 2);
        let after_second = core.browse_saved_source(source_id, String::new()).await?;
        assert!(after_second.files[0].imported);
        Ok::<_, LekisError>(())
    })
}
