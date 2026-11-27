use super::{account, db, token, updated, History, Snapshot};
use crate::store::{Result, Visibility};
use crate::{as_message, clipboard_image, AppState, DEVICE_HEADER};
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use reqwest::{StatusCode, Url};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};
use uuid::Uuid;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Favorite {
    pub id: Uuid,
    pub name: String,
    pub recorded_at: DateTime<Utc>,
    pub image_bytes: usize,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
    pub pinned: bool,
    pub visibility: Visibility,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Operation {
    operation_id: Uuid,
    id: Uuid,
    kind: OperationKind,
    name: Option<String>,
    image_png: Option<String>,
    recorded_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    visibility: Option<Visibility>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum OperationKind {
    Favorite,
    RenameFavorite,
    EditFavorite,
    RemoveFavorite,
    RenameHistory,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    id: Uuid,
    kind: ChangeKind,
    name: Option<String>,
    image_png: Option<String>,
    recorded_at: Option<DateTime<Utc>>,
    #[serde(default)]
    visibility: Visibility,
    #[serde(default)]
    hidden: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum ChangeKind {
    Favorite,
    HistoryName,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    changes: Vec<Change>,
    cursor: i64,
    has_more: bool,
}

#[derive(Deserialize)]
struct Receipt {
    accepted: Uuid,
    #[serde(default)]
    hidden: bool,
}

pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS image_favorites(id TEXT PRIMARY KEY, name TEXT NOT NULL,
            recorded_at INTEGER NOT NULL, png BLOB NOT NULL, pinned INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS image_library_cursor(key INTEGER PRIMARY KEY CHECK(key=1), cursor INTEGER NOT NULL);
        INSERT OR IGNORE INTO image_library_cursor VALUES(1,0);
        CREATE TABLE IF NOT EXISTS image_library_outbox(id TEXT NOT NULL, history INTEGER NOT NULL,
            operation_id TEXT NOT NULL UNIQUE, kind TEXT NOT NULL, name TEXT, png BLOB, recorded_at INTEGER);
        CREATE INDEX IF NOT EXISTS image_library_pending ON image_library_outbox(id,history);
        CREATE TABLE IF NOT EXISTS device_image_favorites(id TEXT PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS image_outbox_visibility(operation_id TEXT PRIMARY KEY, device INTEGER NOT NULL);
    ")?;
    Ok(())
}

fn checked_name(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() || value.encode_utf16().count() > 240 || value.contains('\0') {
        return Err("图片名称需为 1 至 240 字，不能包含控制字符".into());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db::initialize(&db).unwrap();
        initialize(&db).unwrap();
        db
    }

    fn image() -> Vec<u8> {
        clipboard_image::encode(
            arboard::ImageData {
                width: 2,
                height: 1,
                bytes: vec![254; 8].into(),
            },
            5,
        )
        .unwrap()
    }

    #[test]
    fn original_bytes_and_favorite_survive_pruned_history() {
        let mut db = database();
        let png = image();
        let id = Uuid::new_v4();
        let date = Utc::now() - chrono::Duration::days(8);
        db::insert(
            &db,
            &db::Record {
                id,
                device_id: Uuid::new_v4(),
                device_name: "设备".into(),
                text: String::new(),
                recorded_at: date,
                image_png: Some(png.clone()),
                manual: false,
            },
            false,
        )
        .unwrap();
        let page = Page {
            cursor: 1,
            has_more: false,
            changes: vec![Change {
                id,
                kind: ChangeKind::Favorite,
                name: Some("证件照".into()),
                image_png: Some(STANDARD.encode(&png)),
                recorded_at: Some(date),
                visibility: Visibility::Shared,
                hidden: false,
            }],
        };
        assert_eq!(apply(&mut db, page).unwrap(), Some(true));
        assert!(db::prune(&db, Utc::now().timestamp_millis()).unwrap());
        assert!(db::content(&db, id).is_err());
        assert_eq!(super::png(&db, id).unwrap(), png);
        let row = list(&db).unwrap().pop().unwrap();
        assert_eq!(
            (row.name.as_str(), row.image_width, row.image_height),
            ("证件照", Some(2), Some(1))
        );
    }

    #[test]
    fn outbox_preserves_retry_id_and_pending_edit_until_acknowledged() {
        let mut db = database();
        let id = Uuid::new_v4();
        let date = Utc::now();
        let png = image();
        favorite_put(&db, id, "本地编辑", date.timestamp_millis(), &png).unwrap();
        enqueue(
            &db,
            id,
            OperationKind::RenameFavorite,
            Some("本地编辑"),
            None,
        )
        .unwrap();
        let operation = next(&db).unwrap().unwrap();
        assert_eq!(
            next(&db).unwrap().unwrap().operation_id,
            operation.operation_id
        );
        let page = || Page {
            cursor: 1,
            has_more: false,
            changes: vec![Change {
                id,
                kind: ChangeKind::Favorite,
                name: Some("服务端编辑".into()),
                image_png: Some(STANDARD.encode(&png)),
                recorded_at: Some(date),
                visibility: Visibility::Shared,
                hidden: false,
            }],
        };
        assert_eq!(apply(&mut db, page()).unwrap(), None);
        assert_eq!(cursor(&db).unwrap(), 0);
        assert_eq!(list(&db).unwrap()[0].name, "本地编辑");
        db.execute("DELETE FROM image_library_outbox", []).unwrap();
        assert_eq!(apply(&mut db, page()).unwrap(), Some(true));
        assert_eq!(list(&db).unwrap()[0].name, "服务端编辑");
    }

    #[test]
    fn hidden_images_evict_stale_favorite_without_touching_history() {
        let mut db = database();
        let id = Uuid::new_v4();
        let date = Utc::now();
        let png = image();
        db::insert(
            &db,
            &db::Record {
                id,
                device_id: Uuid::new_v4(),
                device_name: "设备".into(),
                text: String::new(),
                recorded_at: date,
                image_png: Some(png.clone()),
                manual: false,
            },
            false,
        )
        .unwrap();
        favorite_put(&db, id, "旧收藏", date.timestamp_millis(), &png).unwrap();
        enqueue_with_visibility(
            &db,
            id,
            OperationKind::EditFavorite,
            Some("离线改名"),
            None,
            Some(Visibility::Device),
        )
        .unwrap();
        assert_eq!(
            next(&db).unwrap().unwrap().visibility,
            Some(Visibility::Device)
        );
        let page = Page {
            cursor: 1,
            has_more: false,
            changes: vec![Change {
                id,
                kind: ChangeKind::Favorite,
                name: None,
                image_png: None,
                recorded_at: None,
                visibility: Visibility::Shared,
                hidden: true,
            }],
        };
        assert_eq!(apply(&mut db, page).unwrap(), Some(true));
        assert!(list(&db).unwrap().is_empty());
        assert!(next(&db).unwrap().is_none());
        assert_eq!(db::content(&db, id).unwrap().1, Some(png));
    }

    #[test]
    fn edited_text_never_replaces_queued_original() {
        let db = database();
        let id = Uuid::new_v4();
        db::insert(
            &db,
            &db::Record {
                id,
                device_id: Uuid::new_v4(),
                device_name: "设备".into(),
                text: "原始文字".into(),
                recorded_at: Utc::now(),
                image_png: None,
                manual: false,
            },
            true,
        )
        .unwrap();
        db::edit_text(&db, id, "本机文字\n第二行").unwrap();
        assert_eq!(db::content(&db, id).unwrap().0, "本机文字\n第二行");
        assert_eq!(db::batch(&db, true).unwrap()[0].text, "原始文字");
        db::flag(&db, id, "remove", false).unwrap();
        assert!(db::content(&db, id).is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM clipboard_edits", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

fn favorite_put(db: &Connection, id: Uuid, name: &str, recorded_at: i64, png: &[u8]) -> Result<()> {
    db.execute("INSERT INTO image_favorites(id,name,recorded_at,png) VALUES(?1,?2,?3,?4)
        ON CONFLICT(id) DO UPDATE SET name=excluded.name, recorded_at=excluded.recorded_at,png=excluded.png",
        params![id.to_string(), name, recorded_at, png])?;
    Ok(())
}

pub(crate) fn list(db: &Connection) -> Result<Vec<Favorite>> {
    let mut query = db.prepare(
        "SELECT id,name,recorded_at,length(png),substr(png,17,8),pinned,
        EXISTS(SELECT 1 FROM device_image_favorites AS scoped WHERE scoped.id=image_favorites.id)
        FROM image_favorites ORDER BY recorded_at DESC,id",
    )?;
    let mut rows = query.query([])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let (image_width, image_height) = db::image_size(row.get(4)?);
        items.push(Favorite {
            id: row.get::<_, String>(0)?.parse()?,
            name: row.get(1)?,
            recorded_at: db::date(row.get(2)?)?,
            image_bytes: row.get(3)?,
            image_width,
            image_height,
            pinned: row.get(5)?,
            visibility: if row.get(6)? {
                Visibility::Device
            } else {
                Visibility::Shared
            },
        });
    }
    Ok(items)
}

fn set_visibility(db: &Connection, id: Uuid, visibility: Visibility) -> Result<()> {
    if visibility == Visibility::Device {
        db.execute(
            "INSERT OR IGNORE INTO device_image_favorites VALUES(?1)",
            [id.to_string()],
        )?;
    } else {
        db.execute(
            "DELETE FROM device_image_favorites WHERE id=?1",
            [id.to_string()],
        )?;
    }
    Ok(())
}

fn png(db: &Connection, id: Uuid) -> Result<Vec<u8>> {
    db.query_row(
        "SELECT png FROM image_favorites WHERE id=?1",
        [id.to_string()],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| "这张图片已不在收藏中".into())
}

fn enqueue(
    db: &Connection,
    id: Uuid,
    kind: OperationKind,
    name: Option<&str>,
    image: Option<(&[u8], i64)>,
) -> Result<()> {
    enqueue_with_visibility(db, id, kind, name, image, None)
}

fn enqueue_with_visibility(
    db: &Connection,
    id: Uuid,
    kind: OperationKind,
    name: Option<&str>,
    image: Option<(&[u8], i64)>,
    visibility: Option<Visibility>,
) -> Result<()> {
    let kind_name = match kind {
        OperationKind::Favorite => "favorite",
        OperationKind::RenameFavorite => "renameFavorite",
        OperationKind::EditFavorite => "editFavorite",
        OperationKind::RemoveFavorite => "removeFavorite",
        OperationKind::RenameHistory => "renameHistory",
    };
    let operation = Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO image_library_outbox VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![
            id.to_string(),
            matches!(kind, OperationKind::RenameHistory),
            operation,
            kind_name,
            name,
            image.map(|(png, _)| png),
            image.map(|(_, date)| date)
        ],
    )?;
    if let Some(visibility) = visibility {
        db.execute(
            "INSERT INTO image_outbox_visibility VALUES(?1,?2)",
            params![operation, visibility == Visibility::Device],
        )?;
    }
    Ok(())
}

fn next(db: &Connection) -> Result<Option<Operation>> {
    let mut query = db.prepare("SELECT operation_id,id,kind,name,png,recorded_at,scope.device FROM image_library_outbox AS outbox
        LEFT JOIN image_outbox_visibility AS scope USING(operation_id)
        WHERE NOT history OR NOT EXISTS (SELECT 1 FROM clipboard_history AS clips WHERE clips.id=outbox.id AND clips.pending)
        ORDER BY outbox.rowid LIMIT 1")?;
    let mut rows = query.query([])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let kind = match row.get::<_, String>(2)?.as_str() {
        "favorite" => OperationKind::Favorite,
        "renameFavorite" => OperationKind::RenameFavorite,
        "editFavorite" => OperationKind::EditFavorite,
        "removeFavorite" => OperationKind::RemoveFavorite,
        "renameHistory" => OperationKind::RenameHistory,
        _ => return Err("未知的图片同步操作".into()),
    };
    Ok(Some(Operation {
        operation_id: row.get::<_, String>(0)?.parse()?,
        id: row.get::<_, String>(1)?.parse()?,
        kind,
        name: row.get(3)?,
        image_png: row
            .get::<_, Option<Vec<u8>>>(4)?
            .map(|png| STANDARD.encode(png)),
        recorded_at: row.get::<_, Option<i64>>(5)?.map(db::date).transpose()?,
        visibility: row.get::<_, Option<bool>>(6)?.map(|device| {
            if device {
                Visibility::Device
            } else {
                Visibility::Shared
            }
        }),
    }))
}

fn remove_hidden(db: &Connection, id: Uuid) -> Result<bool> {
    let id = id.to_string();
    db.execute("DELETE FROM image_outbox_visibility WHERE operation_id IN (SELECT operation_id FROM image_library_outbox WHERE id=?1 AND NOT history)", [&id])?;
    db.execute(
        "DELETE FROM image_library_outbox WHERE id=?1 AND NOT history",
        [&id],
    )?;
    db.execute("DELETE FROM device_image_favorites WHERE id=?1", [&id])?;
    Ok(db.execute("DELETE FROM image_favorites WHERE id=?1", [&id])? != 0)
}

fn cursor(db: &Connection) -> Result<i64> {
    Ok(db.query_row(
        "SELECT cursor FROM image_library_cursor WHERE key=1",
        [],
        |row| row.get(0),
    )?)
}

fn apply(db: &mut Connection, page: Page) -> Result<Option<bool>> {
    let tx = db.transaction()?;
    let previous = cursor(&tx)?;
    if page.cursor < previous
        || ((!page.changes.is_empty() || page.has_more) && page.cursor <= previous)
    {
        return Err("图片同步游标没有正确推进".into());
    }
    let mut changed = false;
    for entry in page.changes {
        let history = matches!(entry.kind, ChangeKind::HistoryName);
        if entry.hidden {
            if history
                || entry.name.is_some()
                || entry.image_png.is_some()
                || entry.recorded_at.is_some()
            {
                return Err("飞牛返回了不可见的图片正文".into());
            }
            changed |= remove_hidden(&tx, entry.id)?;
            continue;
        }
        let pending: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM image_library_outbox WHERE id=?1 AND history=?2)",
            params![entry.id.to_string(), history],
            |row| row.get(0),
        )?;
        if pending {
            return Ok(None);
        }
        match (entry.kind, entry.name, entry.image_png, entry.recorded_at) {
            (ChangeKind::HistoryName, Some(name), None, None) => {
                changed |= db::name_image(&tx, entry.id, checked_name(&name)?, false)?;
            }
            (ChangeKind::Favorite, Some(name), Some(png), Some(date)) => {
                favorite_put(
                    &tx,
                    entry.id,
                    checked_name(&name)?,
                    date.timestamp_millis(),
                    &clipboard_image::from_base64(&png, 5)?,
                )?;
                set_visibility(&tx, entry.id, entry.visibility)?;
                changed = true;
            }
            (ChangeKind::Favorite, None, None, None) => {
                set_visibility(&tx, entry.id, Visibility::Shared)?;
                changed |= tx.execute(
                    "DELETE FROM image_favorites WHERE id=?1",
                    [entry.id.to_string()],
                )? != 0;
            }
            _ => return Err("飞牛返回了无效的图片变更".into()),
        }
    }
    tx.execute(
        "UPDATE image_library_cursor SET cursor=?1 WHERE key=1",
        [page.cursor],
    )?;
    tx.commit()?;
    Ok(Some(changed))
}

pub(super) async fn sync(history: &History, state: &AppState, app: &AppHandle) -> Result<()> {
    let _network = history.image_network.lock().await;
    let Some(profile) = state.profile.lock().await.clone() else {
        return Ok(());
    };
    let account = Some(profile.account_id);
    let token = token(&profile)?;
    let base = Url::parse(&profile.server)?;
    let mut upgrade_required = false;
    for _ in 0..20 {
        let operation = {
            let _local = history.local();
            next(&history.database(account)?)?
        };
        let Some(operation) = operation else {
            break;
        };
        let endpoint = if operation.visibility.is_some() {
            "api/image-library/device-operations"
        } else {
            "api/image-library/operations"
        };
        let reply = state
            .http
            .post(base.join(endpoint)?)
            .bearer_auth(&token)
            .header(DEVICE_HEADER, &state.device)
            .json(&operation)
            .send()
            .await?;
        if reply.status() == StatusCode::NOT_FOUND {
            upgrade_required = true;
            break;
        }
        let receipt: Receipt = reply.error_for_status()?.json().await?;
        if receipt.accepted != operation.operation_id {
            return Err("飞牛返回了无效的图片操作回执".into());
        }
        let changed = {
            let _local = history.local();
            let mut database = history.database(account)?;
            let tx = database.transaction()?;
            let changed = if receipt.hidden {
                remove_hidden(&tx, operation.id)?
            } else {
                tx.execute(
                    "DELETE FROM image_library_outbox WHERE operation_id=?1",
                    [receipt.accepted.to_string()],
                )?;
                tx.execute(
                    "DELETE FROM image_outbox_visibility WHERE operation_id=?1",
                    [receipt.accepted.to_string()],
                )?;
                false
            };
            tx.commit()?;
            changed
        };
        if changed {
            updated(app);
        }
    }
    for _ in 0..25 {
        let before = {
            let _local = history.local();
            cursor(&history.database(account)?)?
        };
        let reply = state
            .http
            .get(base.join("api/image-library/changes")?)
            .bearer_auth(&token)
            .header(DEVICE_HEADER, &state.device)
            .query(&[("cursor", before), ("limit", 50)])
            .send()
            .await?;
        if reply.status() == StatusCode::NOT_FOUND && before == 0 {
            break;
        }
        let page: Page = reply.error_for_status()?.json().await?;
        let more = page.has_more;
        let Some(changed) = ({
            let _local = history.local();
            apply(&mut history.database(account)?, page)?
        }) else {
            break;
        };
        if changed {
            updated(app);
        }
        if !more {
            break;
        }
    }
    if upgrade_required {
        return Err("飞牛尚未升级，图片操作保留在待同步队列".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn history_edit_text(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    text: String,
) -> std::result::Result<Snapshot, String> {
    let account = account(&state).await;
    let result = (|| -> Result<_> {
        if text.trim().is_empty() || text.encode_utf16().count() > 16384 || text.contains('\0') {
            return Err("请填写不超过 16384 字的有效文字".into());
        }
        let _local = history.local();
        let database = history.database(account)?;
        db::prune(&database, Utc::now().timestamp_millis())?;
        db::edit_text(&database, id, &text)
    })();
    result.map_err(as_message)?;
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn history_rename_image(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    name: String,
) -> std::result::Result<Snapshot, String> {
    let account = account(&state).await;
    let result = (|| -> Result<_> {
        let name = checked_name(&name)?;
        let _local = history.local();
        let mut database = history.database(account)?;
        let now = Utc::now().timestamp_millis();
        db::prune(&database, now)?;
        let tx = database.transaction()?;
        if !db::name_image(&tx, id, name, true)? {
            return Err("这张图片已不在剪贴板历史".into());
        }
        let eligible: bool = tx.query_row("SELECT pending OR coalesce(remote_expiry>?2,0) OR uploaded FROM clipboard_history WHERE id=?1",
            params![id.to_string(), now], |row| row.get(0))?;
        if account.is_some() && eligible {
            enqueue(&tx, id, OperationKind::RenameHistory, Some(name), None)?;
        }
        tx.commit()?;
        Ok(())
    })();
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    history.snapshot(account).map_err(as_message)
}

#[tauri::command]
pub(crate) async fn image_favorites(
    history: State<'_, History>,
    state: State<'_, AppState>,
) -> std::result::Result<Vec<Favorite>, String> {
    let account = account(&state).await;
    history.favorites(account).map_err(as_message)
}

#[derive(Serialize)]
pub(crate) struct ImageDraft {
    png: String,
    name: String,
}

#[tauri::command]
pub(crate) async fn choose_favorite_image(
    window: tauri::WebviewWindow,
    history: State<'_, History>,
) -> std::result::Result<Option<ImageDraft>, String> {
    let limit = history.local().preferences.settings.image_limit_mb;
    let Some(file) = rfd::AsyncFileDialog::new()
        .set_parent(&window)
        .set_title("选择收藏图片")
        .add_filter("图片", &["png", "jpg", "jpeg", "webp"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let path = file.path().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let png = clipboard_image::import_png(&path, limit).map_err(as_message)?;
        let mut name = String::new();
        for character in file
            .file_name()
            .trim()
            .chars()
            .filter(|character| !character.is_control())
        {
            if name.encode_utf16().count() + character.len_utf16() > 240 {
                break;
            }
            name.push(character);
        }
        if name.trim().is_empty() {
            name = "收藏图片".into();
        }
        Ok(Some(ImageDraft {
            png: STANDARD.encode(png),
            name,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn import_favorite_image(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    image_png: String,
    name: String,
    visibility: Visibility,
) -> std::result::Result<(), String> {
    let account = account(&state).await;
    let limit = history.local().preferences.settings.image_limit_mb;
    let png = clipboard_image::from_base64(&image_png, limit).map_err(as_message)?;
    let result = (|| -> Result<_> {
        let name = checked_name(&name)?;
        let _local = history.local();
        let mut database = history.database(account)?;
        let tx = database.transaction()?;
        let id = Uuid::new_v4();
        let date = Utc::now().timestamp_millis();
        favorite_put(&tx, id, name, date, &png)?;
        set_visibility(&tx, id, visibility)?;
        if account.is_some() {
            enqueue_with_visibility(
                &tx,
                id,
                OperationKind::Favorite,
                Some(name),
                Some((&png, date)),
                (visibility == Visibility::Device).then_some(visibility),
            )?;
        }
        tx.commit()?;
        Ok(())
    })();
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    Ok(())
}

#[tauri::command]
pub(crate) async fn image_favorite(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    name: String,
) -> std::result::Result<(), String> {
    let account = account(&state).await;
    let result = (|| -> Result<_> {
        let name = checked_name(&name)?;
        let _local = history.local();
        let mut database = history.database(account)?;
        db::prune(&database, Utc::now().timestamp_millis())?;
        let tx = database.transaction()?;
        let (_, png) = db::content(&tx, id)?;
        let png = png.ok_or("这条记录不是图片")?;
        if png.len() > 5 * 1024 * 1024 {
            return Err("收藏图片不能超过 5 MB".into());
        }
        clipboard_image::dimensions(&png)?;
        let date: i64 = tx.query_row(
            "SELECT recorded_at FROM clipboard_history WHERE id=?1",
            [id.to_string()],
            |row| row.get(0),
        )?;
        favorite_put(&tx, id, name, date, &png)?;
        if account.is_some() {
            enqueue(
                &tx,
                id,
                OperationKind::Favorite,
                Some(name),
                Some((&png, date)),
            )?;
        }
        tx.commit()?;
        Ok(())
    })();
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    Ok(())
}

async fn edit_favorite(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    name: Option<&str>,
    visibility: Option<Visibility>,
) -> std::result::Result<(), String> {
    let account = account(&state).await;
    let result = (|| -> Result<_> {
        let name = name.map(checked_name).transpose()?;
        let _local = history.local();
        let mut database = history.database(account)?;
        let tx = database.transaction()?;
        let affected = if let Some(name) = name {
            tx.execute(
                "UPDATE image_favorites SET name=?2 WHERE id=?1",
                params![id.to_string(), name],
            )?
        } else {
            tx.execute("DELETE FROM image_favorites WHERE id=?1", [id.to_string()])?
        };
        if affected != 1 {
            return Err("这张图片已不在收藏中".into());
        }
        if name.is_none() || visibility.is_some() {
            set_visibility(&tx, id, visibility.unwrap_or_default())?;
        }
        if account.is_some() {
            enqueue_with_visibility(
                &tx,
                id,
                if visibility.is_some() {
                    OperationKind::EditFavorite
                } else if name.is_some() {
                    OperationKind::RenameFavorite
                } else {
                    OperationKind::RemoveFavorite
                },
                name,
                None,
                visibility,
            )?;
        }
        tx.commit()?;
        Ok(())
    })();
    result.map_err(as_message)?;
    history.wake.notify_one();
    updated(&app);
    Ok(())
}

#[tauri::command]
pub(crate) async fn image_favorite_rename(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    name: String,
    visibility: Option<Visibility>,
) -> std::result::Result<(), String> {
    edit_favorite(app, history, state, id, Some(&name), visibility).await
}

#[tauri::command]
pub(crate) async fn image_favorite_remove(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
) -> std::result::Result<(), String> {
    edit_favorite(app, history, state, id, None, None).await
}

#[tauri::command]
pub(crate) async fn image_favorite_pin(
    app: AppHandle,
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    pinned: bool,
) -> std::result::Result<(), String> {
    let account = account(&state).await;
    let result = (|| -> Result<()> {
        let _local = history.local();
        if history.database(account)?.execute(
            "UPDATE image_favorites SET pinned=?2 WHERE id=?1",
            params![id.to_string(), pinned],
        )? != 1
        {
            return Err("这张图片已不在收藏中".into());
        }
        Ok(())
    })();
    result.map_err(as_message)?;
    updated(&app);
    Ok(())
}

#[tauri::command]
pub(crate) async fn image_favorite_preview(
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
    thumbnail: Option<bool>,
) -> std::result::Result<String, String> {
    let account = account(&state).await;
    let result = (|| -> Result<_> {
        let data = png(&history.database(account)?, id)?;
        Ok(STANDARD.encode(clipboard_image::preview(data, thumbnail == Some(true))?))
    })();
    result.map_err(as_message)
}

#[tauri::command]
pub(crate) async fn image_favorite_copy(
    history: State<'_, History>,
    state: State<'_, AppState>,
    id: Uuid,
) -> std::result::Result<(), String> {
    let account = account(&state).await;
    let result = (|| -> Result<()> {
        let mut local = history.local();
        let data = png(&history.database(account)?, id)?;
        arboard::Clipboard::new()?.set_image(clipboard_image::decode(&data)?)?;
        if let Some((account, _)) = local.observed {
            local.observed = Some((account, super::sequence()));
        }
        Ok(())
    })();
    result.map_err(as_message)
}
