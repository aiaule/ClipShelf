use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Bookmark,
    Note,
    Inbox,
    Folder,
    File,
    Command,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Shared,
    Device,
}

impl Visibility {
    pub fn is_shared(&self) -> bool {
        *self == Self::Shared
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub kind: Kind,
    pub title: String,
    pub text: String,
    pub url: String,
    #[serde(default, rename = "iconUrl", skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Visibility::is_shared")]
    pub visibility: Visibility,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub operation_id: Uuid,
    pub item_id: Uuid,
    pub base_version: i64,
    pub item: Option<Item>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Applied,
    Conflict,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub operation_id: Uuid,
    pub status: Status,
    pub version: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub item_id: Uuid,
    pub version: i64,
    pub item: Option<Item>,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub changes: Vec<Change>,
    pub cursor: i64,
    pub has_more: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub(crate) id: Uuid,
    pub(crate) version: i64,
    pub(crate) item: Option<Item>,
    remote: Option<Item>,
    expires_at: Option<String>,
    pub(crate) recorded_at: Option<DateTime<Utc>>,
    pub(crate) pinned: bool,
    pending: bool,
    conflict: bool,
    remote_ready: bool,
}

fn decode(body: Option<String>) -> Result<Option<Item>> {
    body.map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(Into::into)
}

fn encode(item: Option<&Item>) -> Result<Option<String>> {
    item.map(serde_json::to_string)
        .transpose()
        .map_err(Into::into)
}

pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(db)
}

pub fn initialize(path: &Path) -> Result<()> {
    open(path)?.execute_batch("
        PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS remote (
            id TEXT PRIMARY KEY, version INTEGER NOT NULL, body TEXT, expiry TEXT
        );
        CREATE TABLE IF NOT EXISTS draft (
            id TEXT PRIMARY KEY, base INTEGER NOT NULL, body TEXT, operation TEXT, sent TEXT, conflict INTEGER
        );
        CREATE TABLE IF NOT EXISTS state (id INTEGER PRIMARY KEY CHECK(id=1), cursor INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS inbox_local (id TEXT PRIMARY KEY, text TEXT, pinned INTEGER NOT NULL DEFAULT 0,
            removed INTEGER NOT NULL DEFAULT 0, recorded_at TEXT);
        CREATE TABLE IF NOT EXISTS approved_commands (id TEXT PRIMARY KEY, command TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS hidden_items (id TEXT PRIMARY KEY);
        INSERT OR IGNORE INTO state VALUES(1, 0);
    ")?;
    Ok(())
}

pub fn rows(db: &Connection) -> Result<Vec<Row>> {
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let mut query = db.prepare("
        WITH ids AS (SELECT id FROM remote UNION SELECT id FROM draft)
        SELECT ids.id, CASE WHEN draft.id IS NULL THEN remote.body ELSE draft.body END,
            CASE WHEN remote.expiry IS NULL OR remote.expiry>?1 THEN remote.body END,
            remote.expiry, draft.id IS NOT NULL, draft.conflict IS NOT NULL,
            COALESCE(draft.base, remote.version, 0), COALESCE(remote.version, 0) >= COALESCE(draft.conflict, 0),
            inbox_local.text, coalesce(inbox_local.pinned,0), inbox_local.recorded_at
        FROM ids LEFT JOIN remote USING(id) LEFT JOIN draft USING(id) LEFT JOIN inbox_local USING(id)
        WHERE draft.conflict IS NOT NULL OR (NOT coalesce(inbox_local.removed,0) AND
            (CASE WHEN draft.id IS NULL THEN remote.body ELSE draft.body END) IS NOT NULL AND
            (remote.expiry IS NULL OR remote.expiry>?1))
        ORDER BY draft.id IS NULL, remote.version IS NULL DESC, COALESCE(draft.rowid, remote.rowid) DESC
    ")?;
    let mut result = Vec::new();
    let mut cursor = query.query([now])?;
    while let Some(row) = cursor.next()? {
        let mut item = decode(row.get(1)?)?;
        let expiry: Option<String> = row.get(3)?;
        let mut recorded_at = None;
        let mut pinned = false;
        if let Some(item) = item.as_mut().filter(|item| item.kind == Kind::Inbox) {
            if let Some(text) = row.get::<_, Option<String>>(8)? {
                item.text = text;
            }
            pinned = row.get(9)?;
            recorded_at = if let Some(date) = expiry.as_deref() {
                Some(
                    DateTime::parse_from_rfc3339(date)?.with_timezone(&Utc)
                        - chrono::Duration::hours(24),
                )
            } else {
                row.get::<_, Option<String>>(10)?
                    .map(|date| date.parse())
                    .transpose()?
            };
        }
        result.push(Row {
            id: Uuid::parse_str(&row.get::<_, String>(0)?)?,
            version: row.get(6)?,
            item,
            remote: decode(row.get(2)?)?,
            expires_at: expiry,
            recorded_at,
            pinned,
            pending: row.get(4)?,
            conflict: row.get(5)?,
            remote_ready: row.get(7)?,
        });
    }
    Ok(result)
}

pub fn save(db: &mut Connection, id: Uuid, base: i64, item: Option<&Item>) -> Result<()> {
    save_item(db, id, base, item, true)
}

pub fn save_local(db: &mut Connection, id: Uuid, item: Option<&Item>) -> Result<()> {
    save_item(db, id, 0, item, false)
}

fn save_item(
    db: &mut Connection,
    id: Uuid,
    base: i64,
    item: Option<&Item>,
    sync: bool,
) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let id = id.to_string();
    let replacement = match item {
        Some(next) if next.summary.is_none() && matches!(next.kind, Kind::Note | Kind::Bookmark) => {
            inherit_summary(&tx, &id, next)?
        }
        _ => None,
    };
    let item = replacement.as_ref().or(item);
    if sync {
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM hidden_items WHERE id=?1)",
            [&id],
            |row| row.get::<_, bool>(0),
        )? {
            return Err("这条收藏已不在本机可见范围".into());
        }
        tx.execute(
            "
        INSERT INTO draft(id, base, body) VALUES (?1, ?3, ?2)
        ON CONFLICT(id) DO UPDATE SET body=excluded.body
    ",
            params![id, encode(item)?, base],
        )?;
    } else if let Some(item) = item {
        put(&tx, &id, 0, encode(Some(item))?, None)?;
    } else {
        tx.execute("DELETE FROM remote WHERE id=?1", [&id])?;
    }
    if item.is_some_and(|item| item.kind == Kind::Inbox) {
        tx.execute("INSERT INTO inbox_local(id,recorded_at) VALUES (?1,?2)
            ON CONFLICT(id) DO UPDATE SET recorded_at=coalesce(inbox_local.recorded_at,excluded.recorded_at)",
            params![id, Utc::now().to_rfc3339()])?;
    }
    if let Some(item) = item.filter(|item| item.kind == Kind::Command) {
        tx.execute("INSERT INTO approved_commands VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET command=excluded.command",
            params![id, item.text])?;
    } else {
        tx.execute("DELETE FROM approved_commands WHERE id=?1", [&id])?;
    }
    tx.commit()?;
    Ok(())
}

fn inherit_summary(tx: &Transaction<'_>, id: &str, next: &Item) -> Result<Option<Item>> {
    let previous: Option<String> = tx.query_row(
        "SELECT CASE WHEN draft.id IS NULL THEN remote.body ELSE draft.body END
         FROM (SELECT ?1 AS id) AS target LEFT JOIN draft USING(id) LEFT JOIN remote USING(id)",
        [id],
        |row| row.get(0),
    )?;
    Ok(decode(previous)?
        .filter(|previous| {
            previous.kind == next.kind && previous.text == next.text && previous.url == next.url
        })
        .and_then(|previous| previous.summary)
        .map(|summary| Item {
            summary: Some(summary),
            ..next.clone()
        }))
}

pub fn launch_target(db: &Connection, id: Uuid) -> Result<(Kind, String)> {
    let id = id.to_string();
    let (body, approved, conflict): (Option<String>, Option<String>, bool) = db.query_row("
        SELECT CASE WHEN draft.id IS NULL THEN remote.body ELSE draft.body END, approved_commands.command, draft.conflict IS NOT NULL
        FROM (SELECT ?1 AS id) LEFT JOIN remote USING(id) LEFT JOIN draft USING(id) LEFT JOIN approved_commands USING(id)
    ", [&id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    let item = decode(body)?.ok_or("这条收藏已不存在")?;
    if conflict || item.visibility != Visibility::Device {
        return Err("请先在本机确认这条收藏".into());
    }
    match item.kind {
        Kind::Folder | Kind::File => Ok((item.kind, item.text)),
        Kind::Command if approved.as_deref() == Some(&item.text) => Ok((item.kind, item.text)),
        Kind::Command => Err("请先编辑并保存命令，再运行".into()),
        _ => Err("这条收藏不支持本机打开操作".into()),
    }
}

pub(crate) fn update_inbox_local(
    db: &mut Connection,
    id: Uuid,
    action: &str,
    text: Option<&str>,
    pinned: Option<bool>,
) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let visible: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM (SELECT ?1 AS id) AS target
        LEFT JOIN remote USING(id) LEFT JOIN draft USING(id) LEFT JOIN inbox_local USING(id)
        WHERE (CASE WHEN draft.id IS NULL THEN remote.body ELSE draft.body END)->>'kind'='inbox'
            AND NOT coalesce(inbox_local.removed,0) AND (remote.expiry IS NULL OR remote.expiry>?2))",
        params![id.to_string(), now], |row| row.get(0))?;
    if !visible {
        return Err("这条文字已不在剪贴板收件箱".into());
    }
    let id = id.to_string();
    match action {
        "edit" => {
            tx.execute("INSERT INTO inbox_local(id,text) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET text=excluded.text", params![id,text])?;
        }
        "pin" => {
            tx.execute("INSERT INTO inbox_local(id,pinned) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET pinned=excluded.pinned", params![id,pinned])?;
        }
        "remove" => {
            tx.execute("INSERT INTO inbox_local(id,removed) VALUES(?1,1) ON CONFLICT(id) DO UPDATE SET removed=1,text=NULL,pinned=0", [id])?;
        }
        _ => return Err("未知的收件箱操作".into()),
    }
    tx.commit()?;
    Ok(())
}

pub fn resolve(db: &mut Connection, id: Uuid, keep_local: bool) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let id = id.to_string();
    let count = if keep_local {
        tx.execute("
            UPDATE draft SET base=max(conflict, COALESCE((SELECT version FROM remote WHERE id=?1), 0)), conflict=NULL
            WHERE id=?1 AND conflict IS NOT NULL
        ", [&id])?
    } else {
        tx.execute(
            "DELETE FROM draft WHERE id=?1 AND conflict IS NOT NULL AND
            coalesce((SELECT version FROM remote WHERE id=?1), 0)>=conflict",
            [&id],
        )?
    };
    if count == 0 {
        return Err("请先同步，确认服务端版本已下载".into());
    }
    tx.commit()?;
    Ok(())
}

pub fn batch(db: &mut Connection) -> Result<Vec<Operation>> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let drafts = {
        let mut query = tx.prepare("SELECT id, base, body, operation, sent FROM draft WHERE conflict IS NULL ORDER BY rowid LIMIT 20")?;
        let entries = query.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?;
        entries.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut result = Vec::new();
    for (id, base_version, draft, operation, sent) in drafts {
        let (operation_id, body) = if let Some(operation) = operation {
            (Uuid::parse_str(&operation)?, sent)
        } else {
            let operation = Uuid::new_v4();
            tx.execute(
                "UPDATE draft SET operation=?1, sent=body WHERE id=?2",
                params![operation.to_string(), id],
            )?;
            (operation, draft)
        };
        result.push(Operation {
            operation_id,
            item_id: Uuid::parse_str(&id)?,
            base_version,
            item: decode(body)?,
        });
    }
    tx.commit()?;
    Ok(result)
}

pub fn receipts(db: &mut Connection, operations: &[Operation], receipts: &[Receipt]) -> Result<()> {
    if receipts.len() != operations.len()
        || receipts.iter().zip(operations).any(|(receipt, op)| {
            receipt.operation_id != op.operation_id
                || receipt.version < 0
                || receipt.status == Status::Applied
                    && op.base_version.checked_add(1) != Some(receipt.version)
        })
    {
        return Err("服务端返回了不匹配的操作回执".into());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for (operation, receipt) in operations.iter().zip(receipts) {
        let id = operation.item_id.to_string();
        if receipt.status == Status::Applied {
            let expiry: Option<String> = if operation
                .item
                .as_ref()
                .is_some_and(|item| item.kind == Kind::Inbox)
            {
                tx.query_row("SELECT expiry FROM remote WHERE id=?1", [&id], |row| {
                    row.get(0)
                })
                .optional()?
                .flatten()
            } else {
                None
            };
            put(
                &tx,
                &id,
                receipt.version,
                encode(operation.item.as_ref())?,
                expiry,
            )?;
            let deleted = tx.execute("DELETE FROM draft WHERE id=?1 AND body IS sent", [&id])?;
            if deleted == 0 {
                tx.execute(
                    "UPDATE draft SET base=?2, operation=NULL, sent=NULL WHERE id=?1",
                    params![id, receipt.version],
                )?;
            }
        } else {
            tx.execute(
                "UPDATE draft SET conflict=?2, operation=NULL, sent=NULL WHERE id=?1",
                params![id, receipt.version],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn cursor(db: &Connection) -> Result<i64> {
    Ok(db.query_row("SELECT cursor FROM state WHERE id=1", [], |row| row.get(0))?)
}

pub fn apply(db: &mut Connection, page: Page) -> Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let previous = cursor(&tx)?;
    if page.cursor < previous
        || page.changes.is_empty() != (page.cursor == previous)
        || page.has_more && page.changes.is_empty()
        || page.changes.iter().any(|change| change.version < 1)
    {
        return Err("服务端返回了不匹配的同步游标".into());
    }
    for change in page.changes {
        if change.hidden && change.item.is_some() {
            return Err("服务端返回了不可见的收藏正文".into());
        }
        let expiry = change
            .expires_at
            .map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
        if !put(
            &tx,
            &change.item_id.to_string(),
            change.version,
            encode(change.item.as_ref())?,
            expiry,
        )? {
            continue;
        }
        let id = change.item_id.to_string();
        if change.hidden {
            tx.execute("INSERT OR IGNORE INTO hidden_items VALUES(?1)", [&id])?;
            tx.execute("DELETE FROM draft WHERE id=?1", [&id])?;
        } else {
            tx.execute("DELETE FROM hidden_items WHERE id=?1", [&id])?;
        }
        if change
            .item
            .as_ref()
            .is_none_or(|item| item.kind != Kind::Command)
        {
            tx.execute("DELETE FROM approved_commands WHERE id=?1 AND NOT EXISTS (SELECT 1 FROM draft WHERE id=?1)", [&id])?;
        }
    }
    tx.execute("UPDATE state SET cursor=?1 WHERE id=1", [page.cursor])?;
    tx.execute("DELETE FROM inbox_local WHERE NOT EXISTS (SELECT 1 FROM draft WHERE draft.id=inbox_local.id)
        AND NOT EXISTS (SELECT 1 FROM remote WHERE remote.id=inbox_local.id AND remote.body->>'kind'='inbox')", [])?;
    tx.commit()?;
    Ok(())
}

fn put(
    tx: &Transaction,
    id: &str,
    version: i64,
    body: Option<String>,
    expiry: Option<String>,
) -> Result<bool> {
    Ok(tx.execute("
        INSERT INTO remote VALUES(?1, ?2, ?3, ?4)
        ON CONFLICT(id) DO UPDATE SET version=excluded.version, body=excluded.body, expiry=excluded.expiry
        WHERE excluded.version>=remote.version
    ", params![id, version, body, expiry])? != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> (Connection, PathBuffer) {
        let path = std::env::temp_dir().join(format!("clipshelf-test-{}.db", Uuid::new_v4()));
        initialize(&path).unwrap();
        (open(&path).unwrap(), PathBuffer(path))
    }

    struct PathBuffer(std::path::PathBuf);
    impl Drop for PathBuffer {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).unwrap();
        }
    }

    fn note(text: &str) -> Item {
        Item {
            kind: Kind::Note,
            title: String::new(),
            text: text.into(),
            url: String::new(),
            icon_url: None,
            tags: vec![],
            summary: None,
            visibility: Visibility::Shared,
        }
    }

    #[test]
    fn summary_round_trips_and_tracks_the_original_content() {
        let (mut local, _path) = database();
        let id = Uuid::new_v4();
        let mut analyzed = note("原始内容");
        analyzed.tags = vec!["阅读".into()];
        analyzed.summary = Some("摘要".into());
        save_local(&mut local, id, Some(&analyzed)).unwrap();
        let mut edited = analyzed.clone();
        edited.title = "新标题".into();
        edited.tags = vec!["笔记".into()];
        edited.summary = None;
        save_local(&mut local, id, Some(&edited)).unwrap();
        assert_eq!(rows(&local).unwrap()[0].item.as_ref().unwrap().summary, analyzed.summary);
        edited.text = "修改后的原文".into();
        save_local(&mut local, id, Some(&edited)).unwrap();
        assert_eq!(rows(&local).unwrap()[0].item, Some(edited.clone()));

        let mut bookmark = Item { kind: Kind::Bookmark, title: "网页".into(), url: "https://example.com/".into(), ..note("") };
        bookmark.summary = Some("网页摘要".into());
        let (mut account, _path) = database();
        apply(&mut account, page(1, vec![change(id, 1, Some(bookmark.clone()))])).unwrap();
        bookmark.summary = None;
        bookmark.title = "修改标题".into();
        save(&mut account, id, 1, Some(&bookmark)).unwrap();
        assert_eq!(batch(&mut account).unwrap()[0].item.as_ref().unwrap().summary.as_deref(), Some("网页摘要"));
        bookmark.url.push_str("other");
        save(&mut account, id, 1, Some(&bookmark)).unwrap();
        assert_eq!(rows(&account).unwrap()[0].item, Some(bookmark));
    }

    #[test]
    fn local_bookmarks_keep_custom_icons_without_a_sync_queue() {
        let (mut local, _local_path) = database();
        let (account, _account_path) = database();
        let id = Uuid::new_v4();
        let mut bookmark = Item {
            kind: Kind::Bookmark,
            title: "示例".into(),
            url: "https://example.com".into(),
            icon_url: Some("https://cdn.example.com/icon.svg?size=32".into()),
            ..note("")
        };
        save_local(&mut local, id, Some(&bookmark)).unwrap();
        let row = rows(&local).unwrap().pop().unwrap();
        assert_eq!(row.item, Some(bookmark.clone()));
        assert!(!row.pending);
        assert!(batch(&mut local).unwrap().is_empty());
        assert!(rows(&account).unwrap().is_empty());
        bookmark.icon_url = None;
        save_local(&mut local, id, Some(&bookmark)).unwrap();
        assert_eq!(rows(&local).unwrap().pop().unwrap().item, Some(bookmark));
        save_local(&mut local, id, None).unwrap();
        assert!(rows(&local).unwrap().is_empty());
    }

    #[test]
    fn inbox_local_changes_do_not_change_the_manual_send_queue() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        let item = Item {
            kind: Kind::Inbox,
            title: String::new(),
            text: "发送的原文".into(),
            url: String::new(),
            icon_url: None,
            tags: Vec::new(),
            summary: None,
            visibility: Visibility::Shared,
        };
        save(&mut db, id, 0, Some(&item)).unwrap();
        update_inbox_local(&mut db, id, "edit", Some("仅本机文字"), None).unwrap();
        update_inbox_local(&mut db, id, "pin", None, Some(true)).unwrap();
        let row = rows(&db).unwrap().pop().unwrap();
        assert_eq!(row.item.unwrap().text, "仅本机文字");
        assert!(row.pinned && row.recorded_at.is_some());
        update_inbox_local(&mut db, id, "remove", None, None).unwrap();
        assert!(rows(&db).unwrap().is_empty());
        assert_eq!(
            decode(
                db.query_row("SELECT body FROM draft", [], |row| row.get(0))
                    .unwrap()
            )
            .unwrap(),
            Some(item)
        );
    }

    fn page(cursor: i64, changes: Vec<Change>) -> Page {
        Page {
            changes,
            cursor,
            has_more: false,
        }
    }

    fn change(id: Uuid, version: i64, item: Option<Item>) -> Change {
        Change {
            item_id: id,
            version,
            item,
            expires_at: None,
            hidden: false,
        }
    }

    #[test]
    fn offline_edit_during_upload_preserves_immutable_replay_and_new_draft() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        save(&mut db, id, 0, Some(&note("first"))).unwrap();
        let first = batch(&mut db).unwrap();
        save(&mut db, id, 0, Some(&note("second"))).unwrap();
        let replay = batch(&mut db).unwrap();
        assert_eq!(replay[0].operation_id, first[0].operation_id);
        assert_eq!(replay[0].item, Some(note("first")));
        receipts(
            &mut db,
            &replay,
            &[Receipt {
                operation_id: replay[0].operation_id,
                status: Status::Applied,
                version: 1,
            }],
        )
        .unwrap();
        let next = batch(&mut db).unwrap();
        assert_ne!(next[0].operation_id, first[0].operation_id);
        assert_eq!(next[0].base_version, 1);
        assert_eq!(next[0].item, Some(note("second")));
    }

    #[test]
    fn conflict_keeps_offline_content_and_resends_with_latest_version() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        apply(
            &mut db,
            page(1, vec![change(id, 1, Some(note("original")))]),
        )
        .unwrap();
        apply(&mut db, page(2, vec![change(id, 2, Some(note("remote")))])).unwrap();
        save(&mut db, id, 1, Some(&note("local"))).unwrap();
        let sent = batch(&mut db).unwrap();
        assert_eq!(sent[0].base_version, 1);
        receipts(
            &mut db,
            &sent,
            &[Receipt {
                operation_id: sent[0].operation_id,
                status: Status::Conflict,
                version: 3,
            }],
        )
        .unwrap();
        assert!(batch(&mut db).unwrap().is_empty());
        assert!(resolve(&mut db, id, false).is_err());
        assert_eq!(rows(&db).unwrap()[0].item, Some(note("local")));
        apply(
            &mut db,
            page(4, vec![change(id, 4, Some(note("remote latest")))]),
        )
        .unwrap();
        resolve(&mut db, id, true).unwrap();
        let next = batch(&mut db).unwrap();
        assert_eq!(next[0].base_version, 4);
        assert_ne!(next[0].operation_id, sent[0].operation_id);
        assert_eq!(next[0].item, Some(note("local")));
    }

    #[test]
    fn duplicate_history_never_resurrects_content_and_invalid_page_cannot_advance() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        apply(&mut db, page(1, vec![change(id, 3, None)])).unwrap();
        apply(
            &mut db,
            page(
                2,
                vec![change(id, 2, Some(note("stale"))), change(id, 3, None)],
            ),
        )
        .unwrap();
        assert!(rows(&db).unwrap().is_empty());
        assert!(apply(&mut db, page(3, vec![])).is_err());
        assert_eq!(cursor(&db).unwrap(), 2);
    }

    #[test]
    fn expired_receipt_is_hidden_even_while_offline() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        let mut item = note("transient");
        item.kind = Kind::Inbox;
        apply(
            &mut db,
            page(
                1,
                vec![Change {
                    item_id: id,
                    version: 1,
                    item: Some(item),
                    expires_at: Some(Utc::now() - chrono::Duration::minutes(1)),
                    hidden: false,
                }],
            ),
        )
        .unwrap();
        assert!(rows(&db).unwrap().is_empty());
    }

    #[test]
    fn hidden_change_removes_cached_content_and_queued_edits() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        apply(&mut db, page(1, vec![change(id, 1, Some(note("shared")))])).unwrap();
        save(&mut db, id, 1, Some(&note("offline edit"))).unwrap();
        let mut hidden = change(id, 2, None);
        hidden.hidden = true;
        apply(&mut db, page(2, vec![hidden])).unwrap();
        assert!(rows(&db).unwrap().is_empty());
        assert!(batch(&mut db).unwrap().is_empty());
        assert!(save(&mut db, id, 1, Some(&note("stale editor"))).is_err());
        apply(
            &mut db,
            page(3, vec![change(id, 3, Some(note("shared again")))]),
        )
        .unwrap();
        assert_eq!(rows(&db).unwrap()[0].item, Some(note("shared again")));
    }

    #[test]
    fn synced_commands_require_exact_local_approval() {
        let (mut db, _path) = database();
        let id = Uuid::new_v4();
        let mut command = Item {
            kind: Kind::Command,
            title: "终端".into(),
            visibility: Visibility::Device,
            ..note("echo first")
        };
        apply(&mut db, page(1, vec![change(id, 1, Some(command.clone()))])).unwrap();
        assert!(launch_target(&db, id).is_err());
        save(&mut db, id, 1, Some(&command)).unwrap();
        assert_eq!(launch_target(&db, id).unwrap().1, "echo first");
        let outgoing = batch(&mut db).unwrap();
        receipts(
            &mut db,
            &outgoing,
            &[Receipt {
                operation_id: outgoing[0].operation_id,
                status: Status::Applied,
                version: 2,
            }],
        )
        .unwrap();
        command.text = "echo changed on server".into();
        apply(&mut db, page(2, vec![change(id, 3, Some(command))])).unwrap();
        assert!(launch_target(&db, id).is_err());
    }
}
