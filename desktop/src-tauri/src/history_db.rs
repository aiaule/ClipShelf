use crate::store::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Record {
    pub id: Uuid,
    pub device_id: Uuid,
    pub device_name: String,
    pub text: String,
    pub recorded_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "png_base64")]
    pub image_png: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
}

mod png_base64 {
    use super::*;

    pub fn serialize<S: serde::Serializer>(
        bytes: &Option<Vec<u8>>,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        bytes
            .as_ref()
            .map(|png| STANDARD.encode(png))
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<Vec<u8>>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|encoded| {
                crate::clipboard_image::from_base64(&encoded, 5).map_err(serde::de::Error::custom)
            })
            .transpose()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Row {
    #[serde(flatten)]
    pub record: Record,
    pub used: bool,
    pub pinned: bool,
    pub image_bytes: Option<usize>,
    pub image_name: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub pending: bool,
    pub synced: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Page {
    pub changes: Vec<Change>,
    pub cursor: i64,
    pub has_more: bool,
}

#[derive(Deserialize)]
pub(crate) struct Change {
    pub id: Uuid,
    pub record: Option<Remote>,
    pub reason: Option<Reason>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Remote {
    #[serde(flatten)]
    pub record: Record,
    pub expires_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Reason {
    Expired,
    Cleared,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Clear {
    pub operation_id: Uuid,
    pub through: i64,
    #[serde(skip)]
    pub deadline: i64,
}

pub(crate) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("
        PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS clipboard_history (
            id TEXT NOT NULL UNIQUE, device_id TEXT NOT NULL, device_name TEXT NOT NULL,
            body TEXT, recorded_at INTEGER NOT NULL, remote_expiry INTEGER,
            local INTEGER NOT NULL, pending INTEGER NOT NULL DEFAULT 0,
            used INTEGER NOT NULL DEFAULT 0, pinned INTEGER NOT NULL DEFAULT 0,
            image_png BLOB, manual INTEGER NOT NULL DEFAULT 0, uploaded INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS clipboard_cursor (key INTEGER PRIMARY KEY CHECK(key=1), cursor INTEGER NOT NULL);
        INSERT OR IGNORE INTO clipboard_cursor VALUES(1,0);
        CREATE TABLE IF NOT EXISTS clipboard_clear (
            key INTEGER PRIMARY KEY CHECK(key=1), operation_id TEXT NOT NULL, through INTEGER NOT NULL, deadline INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS clipboard_clear_ids (id TEXT PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS clipboard_edits (id TEXT PRIMARY KEY, text TEXT, image_name TEXT);
        CREATE TRIGGER IF NOT EXISTS clipboard_edits_prune AFTER UPDATE OF body ON clipboard_history
        WHEN new.body IS NULL BEGIN DELETE FROM clipboard_edits WHERE id=new.id; END;
    ")?;
    let mut columns = db.prepare(
        "SELECT name FROM pragma_table_info('clipboard_history') WHERE name='image_png'",
    )?;
    if !columns.exists([])? {
        db.execute_batch(
            "BEGIN; ALTER TABLE clipboard_history ADD COLUMN image_png BLOB;
            ALTER TABLE clipboard_history ADD COLUMN manual INTEGER NOT NULL DEFAULT 0;
            UPDATE clipboard_cursor SET cursor=0; COMMIT;",
        )?;
    }
    let mut columns = db
        .prepare("SELECT name FROM pragma_table_info('clipboard_history') WHERE name='uploaded'")?;
    if !columns.exists([])? {
        db.execute_batch(
            "BEGIN; ALTER TABLE clipboard_history ADD COLUMN uploaded INTEGER NOT NULL DEFAULT 0;
            UPDATE clipboard_history SET uploaded=1 WHERE remote_expiry>0; COMMIT;",
        )?;
    }
    Ok(())
}

fn expired(now: i64) -> i64 {
    now - 7 * 24 * 60 * 60 * 1000
}

pub(crate) fn prune(db: &Connection, now: i64) -> Result<bool> {
    let count = db.execute("
        UPDATE clipboard_history SET body=NULL,image_png=NULL,pending=0
        WHERE body IS NOT NULL AND NOT pinned
            AND (remote_expiry=0 OR (local AND (NOT manual OR remote_expiry IS NULL) AND recorded_at<=?1)
                 OR ((NOT local OR manual) AND remote_expiry<=?2))
    ", params![expired(now), now])?;
    Ok(count != 0)
}

pub(crate) fn insert(db: &Connection, value: &Record, pending: bool) -> Result<()> {
    db.execute(
        "INSERT INTO clipboard_history (id,device_id,device_name,body,recorded_at,local,pending,image_png,manual)
                VALUES(?1,?2,?3,?4,?5,1,?6,?7,?8)",
        params![
            value.id.to_string(),
            value.device_id.to_string(),
            value.device_name,
            value.text,
            value.recorded_at.timestamp_millis(),
            pending, value.image_png, value.manual
        ],
    )?;
    Ok(())
}

fn record(row: &rusqlite::Row<'_>, image_png: Option<Vec<u8>>) -> Result<Record> {
    Ok(Record {
        id: row.get::<_, String>(0)?.parse()?,
        device_id: row.get::<_, String>(1)?.parse()?,
        device_name: row.get(2)?,
        text: row.get(3)?,
        recorded_at: date(row.get(4)?)?,
        manual: row.get(5)?,
        image_png,
    })
}

pub(crate) fn date(epoch: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(epoch).ok_or_else(|| "历史记录时间无效".into())
}

pub(crate) fn rows(db: &Connection) -> Result<Vec<Row>> {
    let mut query = db.prepare(
        "SELECT h.id,device_id,device_name,coalesce(e.text,body),recorded_at,manual,used,pinned,length(image_png),pending,coalesce(remote_expiry>?1,0),e.image_name,substr(image_png,17,8)
        FROM clipboard_history h LEFT JOIN clipboard_edits e ON h.id=e.id
        WHERE body IS NOT NULL AND h.id NOT IN (SELECT id FROM clipboard_clear_ids)
        ORDER BY recorded_at DESC,h.rowid DESC",
    )?;
    let mut rows = query.query([Utc::now().timestamp_millis()])?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        let (image_width, image_height) = image_size(row.get(12)?);
        results.push(Row {
            record: record(row, None)?,
            used: row.get(6)?,
            pinned: row.get(7)?,
            image_bytes: row.get(8)?,
            image_name: row.get(11)?,
            image_width,
            image_height,
            pending: row.get(9)?,
            synced: row.get(10)?,
        });
    }
    Ok(results)
}

pub(crate) fn content(db: &Connection, id: Uuid) -> Result<(String, Option<Vec<u8>>)> {
    Ok(db.query_row(
        "SELECT coalesce(e.text,body),image_png FROM clipboard_history h LEFT JOIN clipboard_edits e ON h.id=e.id
        WHERE h.id=?1 AND body IS NOT NULL AND h.id NOT IN (SELECT id FROM clipboard_clear_ids)",
        [id.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

pub(crate) fn image_size(header: Option<Vec<u8>>) -> (Option<u32>, Option<u32>) {
    match header.as_deref() {
        Some(header) if header.len() == 8 => (
            header[..4].try_into().ok().map(u32::from_be_bytes),
            header[4..].try_into().ok().map(u32::from_be_bytes),
        ),
        _ => (None, None),
    }
}

pub(crate) fn edit_text(db: &Connection, id: Uuid, text: &str) -> Result<()> {
    let updated = db.execute(
        "INSERT INTO clipboard_edits(id,text)
        SELECT id,?2 FROM clipboard_history WHERE id=?1 AND body IS NOT NULL AND image_png IS NULL
            AND id NOT IN (SELECT id FROM clipboard_clear_ids)
        ON CONFLICT(id) DO UPDATE SET text=excluded.text",
        params![id.to_string(), text],
    )?;
    if updated != 1 {
        return Err("这条文字已不在剪贴板历史".into());
    }
    Ok(())
}

pub(crate) fn name_image(
    db: &Connection,
    id: Uuid,
    name: &str,
    require_visible: bool,
) -> Result<bool> {
    let updated = db.execute("INSERT INTO clipboard_edits(id,image_name)
        SELECT id,?2 FROM clipboard_history WHERE id=?1 AND body IS NOT NULL AND image_png IS NOT NULL
            AND (NOT ?3 OR id NOT IN (SELECT id FROM clipboard_clear_ids))
        ON CONFLICT(id) DO UPDATE SET image_name=excluded.image_name", params![id.to_string(), name, require_visible])?;
    Ok(updated != 0)
}

pub(crate) fn flag(db: &Connection, id: Uuid, action: &str, value: bool) -> Result<()> {
    let sql = match action {
        "used" => "UPDATE clipboard_history SET used=?2",
        "pin" => "UPDATE clipboard_history SET pinned=?2",
        "remove" => "UPDATE clipboard_history SET body=NULL,image_png=NULL,pending=0,pinned=?2",
        _ => unreachable!(),
    };
    let affected = db.execute(&format!("{sql} WHERE id=?1 AND body IS NOT NULL AND id NOT IN (SELECT id FROM clipboard_clear_ids)"),
        params![id.to_string(), value])?;
    if affected != 1 {
        return Err("这条历史已不在当前列表".into());
    }
    Ok(())
}

pub(crate) fn discard_pending(db: &Connection) -> Result<()> {
    db.execute(
        "UPDATE clipboard_history SET pending=0 WHERE pending AND NOT manual",
        [],
    )?;
    Ok(())
}

pub(crate) fn batch(db: &Connection, automated: bool) -> Result<Vec<Record>> {
    let mut query = db.prepare("WITH pending_rows AS (
        SELECT rowid AS position,image_png IS NOT NULL AS image FROM clipboard_history
        WHERE body IS NOT NULL AND pending AND (?1 OR manual)
            AND id NOT IN (SELECT id FROM clipboard_clear_ids) ORDER BY rowid LIMIT 20
        ) SELECT id,device_id,device_name,body,recorded_at,manual,image_png
          FROM pending_rows JOIN clipboard_history ON clipboard_history.rowid=position
          WHERE CASE WHEN (SELECT image FROM pending_rows ORDER BY position LIMIT 1)
             THEN position=(SELECT min(position) FROM pending_rows) ELSE NOT image END ORDER BY position")?;
    let mut rows = query.query([automated])?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        result.push(record(row, row.get(6)?)?);
    }
    Ok(result)
}

pub(crate) fn acknowledge(db: &mut Connection, ids: &[Uuid]) -> Result<()> {
    let tx = db.transaction()?;
    for id in ids {
        tx.execute(
            "UPDATE clipboard_history SET pending=0,uploaded=1 WHERE id=?1",
            [id.to_string()],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn cursor(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT cursor FROM clipboard_cursor WHERE key=1",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn apply(db: &mut Connection, page: Page) -> Result<bool> {
    let tx = db.transaction()?;
    let old = cursor(&tx)?;
    if page.cursor < old
        || page.changes.is_empty() != (page.cursor == old)
        || page.has_more && page.changes.is_empty()
    {
        return Err("服务端返回了无效的历史游标".into());
    }
    let changed = !page.changes.is_empty();
    for event in page.changes {
        match (event.record, event.reason) {
            (Some(remote), None) if remote.record.id == event.id => {
                let value = remote.record;
                tx.execute("INSERT INTO clipboard_history (id,device_id,device_name,body,recorded_at,local,remote_expiry,image_png,manual)
                    VALUES(?1,?2,?3,?4,?5,0,?6,?7,?8) ON CONFLICT(id) DO UPDATE SET remote_expiry=excluded.remote_expiry,pending=0",
                    params![value.id.to_string(), value.device_id.to_string(), value.device_name, value.text,
                    value.recorded_at.timestamp_millis(), remote.expires_at.timestamp_millis(), value.image_png, value.manual])?;
            }
            (None, Some(Reason::Expired)) => {
                tx.execute(
                    "UPDATE clipboard_history SET body=CASE WHEN (local OR pinned) AND NOT manual THEN body END,
                    image_png=CASE WHEN (local OR pinned) AND NOT manual THEN image_png END,
                    pending=0 WHERE id=?1",
                    [event.id.to_string()],
                )?;
            }
            (None, Some(Reason::Cleared)) => {
                tx.execute(
                    "UPDATE clipboard_history SET body=CASE WHEN pinned THEN body END,
                    image_png=CASE WHEN pinned THEN image_png END,pending=0,remote_expiry=0 WHERE id=?1 AND NOT manual",
                    [event.id.to_string()],
                )?;
            }
            _ => return Err("服务端返回了无效的历史变更".into()),
        }
    }
    tx.execute(
        "UPDATE clipboard_cursor SET cursor=?1 WHERE key=1",
        [page.cursor],
    )?;
    tx.commit()?;
    Ok(changed)
}

pub(crate) fn max_row(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT coalesce(max(rowid),0) FROM clipboard_history",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn clear(db: &Connection) -> Result<Option<Clear>> {
    let stored = db
        .query_row(
            "SELECT operation_id,through,deadline FROM clipboard_clear WHERE key=1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    stored
        .map(|(id, through, deadline)| {
            Ok(Clear {
                operation_id: id.parse()?,
                through,
                deadline,
            })
        })
        .transpose()
}

pub(crate) fn start_clear(
    db: &mut Connection,
    through: i64,
    local_through: i64,
    now: i64,
) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO clipboard_clear VALUES(1,?1,?2,?3)",
        params![Uuid::new_v4().to_string(), through, now + 5000],
    )?;
    tx.execute(
        "INSERT INTO clipboard_clear_ids SELECT id FROM clipboard_history
                WHERE rowid<=?1 AND body IS NOT NULL AND NOT pinned AND NOT manual",
        [local_through],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn end_clear(db: &mut Connection, commit: bool) -> Result<()> {
    let tx = db.transaction()?;
    if commit {
        tx.execute(
            "UPDATE clipboard_history SET pending=0,body=CASE WHEN pinned THEN body END,image_png=CASE WHEN pinned THEN image_png END
                    WHERE id IN (SELECT id FROM clipboard_clear_ids)",
            [],
        )?;
    }
    tx.execute_batch("DELETE FROM clipboard_clear_ids; DELETE FROM clipboard_clear;")?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(db: &Connection, id: Uuid) -> Result<String> {
        Ok(content(db, id)?.0)
    }

    fn batch(db: &Connection) -> Result<Vec<Record>> {
        super::batch(db, true)
    }

    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        db
    }

    fn sample(text: &str, recorded_at: i64) -> Record {
        Record {
            id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            device_name: "测试设备".into(),
            text: text.into(),
            recorded_at: date(recorded_at).unwrap(),
            manual: false,
            image_png: None,
        }
    }

    fn event(id: Uuid, reason: Reason, cursor: i64) -> Page {
        Page {
            changes: vec![Change {
                id,
                record: None,
                reason: Some(reason),
            }],
            cursor,
            has_more: false,
        }
    }

    #[test]
    fn clear_is_frozen_undoable_and_keeps_pinned_or_later_local_rows() {
        let mut db = database();
        let first = sample("待删除", 1000);
        let pinned = sample("置顶", 1000);
        let new = sample("后来添加", 1005);
        insert(&db, &first, true).unwrap();
        insert(&db, &pinned, false).unwrap();
        flag(&db, pinned.id, "pin", true).unwrap();
        let frozen = max_row(&db).unwrap();
        start_clear(&mut db, 7, frozen, 1000).unwrap();
        assert_eq!(clear(&db).unwrap().unwrap().deadline, 6000);
        insert(&db, &new, true).unwrap();
        assert_eq!(batch(&db).unwrap()[0].id, new.id);
        assert_eq!(rows(&db).unwrap().len(), 2);
        end_clear(&mut db, false).unwrap();
        assert_eq!(rows(&db).unwrap().len(), 3);
        assert_eq!(batch(&db).unwrap()[0].id, first.id);
        start_clear(&mut db, 7, frozen, 1000).unwrap();
        end_clear(&mut db, true).unwrap();
        assert!(text(&db, first.id).is_err());
        assert_eq!(text(&db, pinned.id).unwrap(), "置顶");
        assert_eq!(text(&db, new.id).unwrap(), "后来添加");
        assert_eq!(batch(&db).unwrap()[0].id, new.id);
    }

    #[test]
    fn expiry_preserves_local_and_remote_pins_but_clear_removes_unpinned_synced_local() {
        let mut db = database();
        let local = sample("自己的历史", 2000);
        let remote = sample("别的设备", 2001);
        insert(&db, &local, true).unwrap();
        apply(
            &mut db,
            Page {
                changes: vec![Change {
                    id: remote.id,
                    record: Some(Remote {
                        record: remote.clone(),
                        expires_at: date(8000).unwrap(),
                    }),
                    reason: None,
                }],
                cursor: 1,
                has_more: false,
            },
        )
        .unwrap();
        flag(&db, remote.id, "pin", true).unwrap();
        apply(&mut db, event(local.id, Reason::Expired, 2)).unwrap();
        apply(&mut db, event(remote.id, Reason::Expired, 3)).unwrap();
        assert_eq!(rows(&db).unwrap().len(), 2);
        assert!(batch(&db).unwrap().is_empty());
        apply(&mut db, event(local.id, Reason::Cleared, 4)).unwrap();
        apply(&mut db, event(remote.id, Reason::Cleared, 5)).unwrap();
        assert_eq!(rows(&db).unwrap()[0].record.id, remote.id);
        flag(&db, remote.id, "pin", false).unwrap();
        prune(&db, 9000).unwrap();
        assert!(rows(&db).unwrap().is_empty());
    }

    #[test]
    fn unpin_removes_cleared_local_copy_but_keeps_a_recent_uncleared_copy() {
        let mut db = database();
        let cleared = sample("已清空", 2000);
        let remaining = sample("未清空", 2001);
        for item in [&cleared, &remaining] {
            insert(&db, item, false).unwrap();
            flag(&db, item.id, "pin", true).unwrap();
        }
        apply(&mut db, event(cleared.id, Reason::Cleared, 1)).unwrap();
        prune(&db, 3000).unwrap();
        assert_eq!(text(&db, cleared.id).unwrap(), "已清空");
        for item in [&cleared, &remaining] {
            flag(&db, item.id, "pin", false).unwrap();
        }
        prune(&db, 3000).unwrap();
        assert!(text(&db, cleared.id).is_err());
        assert_eq!(text(&db, remaining.id).unwrap(), "未清空");
    }

    #[test]
    fn disable_sync_does_not_backfill_and_replayed_download_cannot_restore_removed_copy() {
        let mut db = database();
        let local = sample("不上传", 2000);
        let remote = sample("仅移除本机", 3000);
        insert(&db, &local, true).unwrap();
        discard_pending(&db).unwrap();
        assert!(batch(&db).unwrap().is_empty());
        assert_eq!(text(&db, local.id).unwrap(), "不上传");
        let delivery = |cursor| Page {
            changes: vec![Change {
                id: remote.id,
                reason: None,
                record: Some(Remote {
                    record: remote.clone(),
                    expires_at: date(8000).unwrap(),
                }),
            }],
            cursor,
            has_more: false,
        };
        apply(&mut db, delivery(1)).unwrap();
        flag(&db, remote.id, "remove", false).unwrap();
        apply(&mut db, delivery(2)).unwrap();
        assert!(text(&db, remote.id).is_err());
        assert!(apply(
            &mut db,
            Page {
                changes: vec![],
                cursor: 3,
                has_more: false
            }
        )
        .is_err());
        assert_eq!(cursor(&db).unwrap(), 2);
    }

    #[test]
    fn local_retention_keeps_only_pinned_after_seven_days() {
        let db = database();
        let now = 800_000_000;
        let regular = sample("七天前", expired(now));
        let pinned = sample("很早以前", 1000);
        insert(&db, &regular, true).unwrap();
        insert(&db, &pinned, false).unwrap();
        flag(&db, pinned.id, "pin", true).unwrap();
        assert!(prune(&db, now).unwrap());
        assert_eq!(rows(&db).unwrap()[0].record.id, pinned.id);
        assert!(batch(&db).unwrap().is_empty());
    }

    #[test]
    fn upgrade_keeps_text_and_uploads_manual_images_even_when_automatic_sync_is_off() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE clipboard_history (
            id TEXT NOT NULL UNIQUE,device_id TEXT NOT NULL,device_name TEXT NOT NULL,body TEXT,
            recorded_at INTEGER NOT NULL,remote_expiry INTEGER,local INTEGER NOT NULL,
            pending INTEGER NOT NULL DEFAULT 0,used INTEGER NOT NULL DEFAULT 0,pinned INTEGER NOT NULL DEFAULT 0
        );").unwrap();
        let existing = sample("旧历史", 1000);
        db.execute("INSERT INTO clipboard_history(id,device_id,device_name,body,recorded_at,local) VALUES(?1,?2,?3,?4,1000,1)",
            params![existing.id.to_string(), existing.device_id.to_string(), existing.device_name, existing.text]).unwrap();
        initialize(&db).unwrap();
        initialize(&db).unwrap();
        assert_eq!(text(&db, existing.id).unwrap(), "旧历史");
        let png = Some(vec![1, 2, 3]);
        let automatic = Record {
            image_png: png.clone(),
            ..sample("", 2000)
        };
        let manual = Record {
            image_png: png.clone(),
            manual: true,
            ..sample("", 3000)
        };
        let queued_text = sample("待传文字", 4000);
        insert(&db, &automatic, true).unwrap();
        insert(&db, &queued_text, true).unwrap();
        insert(&db, &manual, true).unwrap();
        assert_eq!(
            batch(&db)
                .unwrap()
                .iter()
                .map(|value| value.id)
                .collect::<Vec<_>>(),
            [automatic.id]
        );
        assert_eq!(super::batch(&db, false).unwrap()[0].id, manual.id);
        assert_eq!(
            rows(&db)
                .unwrap()
                .iter()
                .find(|row| row.record.id == manual.id)
                .unwrap()
                .image_bytes,
            Some(3)
        );
        assert_eq!(content(&db, manual.id).unwrap().1, png);
        discard_pending(&db).unwrap();
        assert_eq!(batch(&db).unwrap()[0].id, manual.id);
        let row = max_row(&db).unwrap();
        start_clear(&mut db, 5, row, 5000).unwrap();
        end_clear(&mut db, true).unwrap();
        assert!(content(&db, automatic.id).is_err());
        assert!(content(&db, manual.id).is_ok());
        apply(&mut db, event(manual.id, Reason::Expired, 1)).unwrap();
        assert!(rows(&db).unwrap().is_empty());
    }
}
