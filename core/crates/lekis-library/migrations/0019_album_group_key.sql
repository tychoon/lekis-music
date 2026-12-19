-- 专辑身份：从 (title_norm, artist_norm) 改为 (group_key, title_norm)。
-- group_key = "<source_id>:<相对目录>"（根目录为空目录部分），远端为 "remote:<source_id>"。
-- 旧逻辑在缺 ALBUMARTIST 时用单曲艺人充当专辑艺人，导致合辑 / 合集（Misc、杂锦、
-- Classical、Man Ray…）和带 feat. 的真专辑被拆成「一首歌一张专辑」。
-- 这里把旧库里同 title_norm 的行合并到最小 id，重定向所有引用；新写入由扫描器带上
-- group_key，旧行（group_key = ''）在下次重扫后由 sweep_orphans 清理。

ALTER TABLE album ADD COLUMN group_key TEXT NOT NULL DEFAULT '';

CREATE TEMP TABLE album_merge_map(old_id INTEGER PRIMARY KEY, new_id INTEGER NOT NULL);
INSERT INTO album_merge_map(old_id, new_id)
  SELECT a.id, (SELECT MIN(b.id) FROM album b WHERE b.title_norm = a.title_norm) FROM album a;

UPDATE track SET album_id = (SELECT new_id FROM album_merge_map WHERE old_id = track.album_id)
  WHERE album_id IS NOT NULL
    AND EXISTS (SELECT 1 FROM album_merge_map WHERE old_id = track.album_id AND old_id <> new_id);

UPDATE remote_album SET album_id = (SELECT new_id FROM album_merge_map WHERE old_id = remote_album.album_id)
  WHERE EXISTS (SELECT 1 FROM album_merge_map WHERE old_id = remote_album.album_id AND old_id <> new_id);

UPDATE enrich_candidate SET album_id = (SELECT new_id FROM album_merge_map WHERE old_id = enrich_candidate.album_id)
  WHERE album_id IS NOT NULL
    AND EXISTS (SELECT 1 FROM album_merge_map WHERE old_id = enrich_candidate.album_id AND old_id <> new_id);

-- 只删掉指向被合并掉的专辑行的关联；保留行的艺人显示文字沿用最小 id 那行，
-- 不改动艺人列表与专辑搜索索引的语义。
DELETE FROM album_artist
  WHERE album_id IN (SELECT old_id FROM album_merge_map WHERE old_id <> new_id);

DELETE FROM album WHERE id IN (SELECT old_id FROM album_merge_map WHERE old_id <> new_id);

DELETE FROM search_index
  WHERE rowid % 4 = 2 AND rowid / 4 NOT IN (SELECT id FROM album);

CREATE UNIQUE INDEX idx_album_group_title ON album(group_key, title_norm);

DROP TABLE album_merge_map;
