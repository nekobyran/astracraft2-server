//! Private community media travels in bounded chunks over the authenticated game session.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::MomentsError;

pub(super) const UPLOAD_PREFIX: &str = "__local_moments_media_v1__";
pub(super) const DOWNLOAD_PREFIX: &str = "__local_moments_media_get_v1__";
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const CHUNK_BYTES: usize = 48_000;

pub(super) fn ensure_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS moments_media (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             owner INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
             data BLOB NOT NULL,
             extension TEXT NOT NULL DEFAULT '',
             width INTEGER NOT NULL DEFAULT 0,
             height INTEGER NOT NULL DEFAULT 0,
             complete INTEGER NOT NULL DEFAULT 0,
             created_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS moments_post_images (
             post_id INTEGER NOT NULL REFERENCES moments_posts(id) ON DELETE CASCADE,
             position INTEGER NOT NULL,
             media_id INTEGER NOT NULL REFERENCES moments_media(id),
             PRIMARY KEY(post_id, position)
         );
         CREATE INDEX IF NOT EXISTS moments_post_images_media ON moments_post_images(media_id);
         CREATE TABLE IF NOT EXISTS moments_reposts (
             post_id INTEGER PRIMARY KEY REFERENCES moments_posts(id) ON DELETE CASCADE,
             source_id INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS moments_reposts_source ON moments_reposts(source_id);",
    )
}

fn uri(id: i64, width: u32, height: u32, extension: &str) -> String {
    format!("localmoments://{id}/{width}x{height}.{extension}")
}

pub(super) fn owned_complete_id(
    db: &Connection,
    owner: i64,
    url: &str,
) -> rusqlite::Result<Option<i64>> {
    let id = url
        .strip_prefix("localmoments://")
        .and_then(|s| s.split('/').next())
        .and_then(|s| s.parse::<i64>().ok());
    let Some(id) = id else { return Ok(None) };
    let row = db.query_row(
        "SELECT width, height, extension FROM moments_media WHERE id=?1 AND owner=?2 AND complete=1",
        params![id, owner],
        |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?, row.get::<_, String>(2)?)),
    ).optional()?;
    Ok(row
        .filter(|(width, height, ext)| uri(id, *width, *height, ext) == url)
        .map(|_| id))
}

pub(super) fn post_images(db: &Connection, post: i64) -> rusqlite::Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT m.id, m.width, m.height, m.extension FROM moments_post_images i
         JOIN moments_media m ON m.id=i.media_id WHERE i.post_id=?1 ORDER BY i.position",
    )?;
    let rows = stmt.query_map([post], |row| {
        Ok(uri(
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            &row.get::<_, String>(3)?,
        ))
    })?;
    rows.collect()
}

pub(super) fn repost_source(db: &Connection, post: i64) -> Result<Option<i64>, MomentsError> {
    Ok(db
        .query_row(
            "SELECT source_id FROM moments_reposts WHERE post_id=?1",
            [post],
            |r| r.get(0),
        )
        .optional()?)
}

pub(super) fn repost_stats(
    db: &Connection,
    viewer: i64,
    source: i64,
) -> rusqlite::Result<(i64, bool)> {
    db.query_row(
        "SELECT COUNT(*), COALESCE(MAX(p.author=?1), 0) FROM moments_reposts r
         JOIN moments_posts p ON p.id=r.post_id JOIN players owner ON owner.id=p.author
         WHERE r.source_id=?2 AND owner.enabled=1 AND owner.deleted_at IS NULL
           AND (p.visibility=1 OR p.author=?1 OR (p.visibility=3 AND EXISTS(
             SELECT 1 FROM social_friends f WHERE f.player_id=p.author AND f.friend_id=?1)))",
        params![viewer, source],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

fn decode_hex(input: &str) -> Option<Vec<u8>> {
    if input.len() % 2 != 0 || input.len() > CHUNK_BYTES * 2 {
        return None;
    }
    input
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |v: u8| match v {
                b'0'..=b'9' => Some(v - b'0'),
                b'a'..=b'f' => Some(v - b'a' + 10),
                _ => None,
            };
            Some(digit(pair[0])? * 16 + digit(pair[1])?)
        })
        .collect()
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 15) as usize] as char);
    }
    output
}

fn image_info(data: &[u8]) -> Option<(&'static str, u32, u32)> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.get(12..16)? == b"IHDR" {
        let width = u32::from_be_bytes(data.get(16..20)?.try_into().ok()?);
        let height = u32::from_be_bytes(data.get(20..24)?.try_into().ok()?);
        return valid_dimensions("png", width, height);
    }
    if data.starts_with(b"\xff\xd8") {
        let mut at = 2;
        while at + 4 <= data.len() {
            if data[at] != 0xff {
                return None;
            }
            while at < data.len() && data[at] == 0xff {
                at += 1;
            }
            let marker = *data.get(at)?;
            at += 1;
            if marker == 0xd9 || marker == 0xda {
                break;
            }
            if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
                continue;
            }
            let length = u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize;
            if length < 2 || at.checked_add(length)? > data.len() {
                return None;
            }
            if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf)
                && length >= 7
            {
                let height = u16::from_be_bytes(data.get(at + 3..at + 5)?.try_into().ok()?) as u32;
                let width = u16::from_be_bytes(data.get(at + 5..at + 7)?.try_into().ok()?) as u32;
                return valid_dimensions("jpg", width, height);
            }
            at += length;
        }
    }
    None
}

fn valid_dimensions(
    ext: &'static str,
    width: u32,
    height: u32,
) -> Option<(&'static str, u32, u32)> {
    (width > 0 && height > 0 && width <= 32768 && height <= 32768).then_some((ext, width, height))
}

pub(super) fn upload(db: &Connection, actor: i64, request: &str) -> Value {
    let parsed: Value = serde_json::from_str(request).unwrap_or(Value::Null);
    let tag = parsed.get("tag").and_then(Value::as_u64).unwrap_or(0);
    let op = parsed.get("op").and_then(Value::as_str).unwrap_or("");
    let failure = || json!({"tag":tag, "op":op, "ok":false});
    let run = || -> rusqlite::Result<Option<Value>> {
        match op {
            "begin" => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|v| v.as_secs() as i64)
                    .unwrap_or(0);
                db.execute(
                    "DELETE FROM moments_media WHERE complete=0 AND created_at < ?1",
                    [now - 86400],
                )?;
                let pending: u32 = db.query_row(
                    "SELECT COUNT(*) FROM moments_media WHERE owner=?1 AND complete=0",
                    [actor],
                    |r| r.get(0),
                )?;
                if pending >= 9 {
                    return Ok(None);
                }
                db.execute(
                    "INSERT INTO moments_media(owner,data,created_at) VALUES (?1,?2,?3)",
                    params![actor, Vec::<u8>::new(), now],
                )?;
                Ok(Some(
                    json!({"tag":tag,"op":op,"ok":true,"id":db.last_insert_rowid()}),
                ))
            }
            "append" | "finish" => {
                let Some(id) = parsed.get("id").and_then(Value::as_i64) else {
                    return Ok(None);
                };
                let Some(mut bytes) = db
                    .query_row(
                        "SELECT data FROM moments_media WHERE id=?1 AND owner=?2 AND complete=0",
                        params![id, actor],
                        |r| r.get::<_, Vec<u8>>(0),
                    )
                    .optional()?
                else {
                    return Ok(None);
                };
                if op == "append" {
                    let Some(offset) = parsed.get("offset").and_then(Value::as_u64) else {
                        return Ok(None);
                    };
                    let Some(chunk) = parsed
                        .get("data")
                        .and_then(Value::as_str)
                        .and_then(decode_hex)
                    else {
                        return Ok(None);
                    };
                    if offset as usize != bytes.len()
                        || chunk.is_empty()
                        || bytes.len() + chunk.len() > MAX_IMAGE_BYTES
                    {
                        return Ok(None);
                    }
                    bytes.extend_from_slice(&chunk);
                    db.execute(
                        "UPDATE moments_media SET data=?1 WHERE id=?2",
                        params![bytes, id],
                    )?;
                    Ok(Some(
                        json!({"tag":tag,"op":op,"ok":true,"id":id,"offset":offset}),
                    ))
                } else {
                    let Some((ext, width, height)) = image_info(&bytes) else {
                        return Ok(None);
                    };
                    db.execute("UPDATE moments_media SET complete=1, extension=?1, width=?2, height=?3 WHERE id=?4", params![ext, width, height, id])?;
                    Ok(Some(
                        json!({"tag":tag,"op":op,"ok":true,"id":id,"url":uri(id,width,height,ext)}),
                    ))
                }
            }
            _ => Ok(None),
        }
    };
    match run() {
        Ok(Some(value)) => value,
        Ok(None) => failure(),
        Err(error) => {
            eprintln!("community media storage error: {error}");
            failure()
        }
    }
}

pub(super) fn download(db: &Connection, actor: i64, request: &str) -> Value {
    let mut parts = request.split(':');
    let id = parts
        .next()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let offset = parts
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    let failure = || json!({"__local_moments_media_chunk__":{"id":id,"offset":offset,"ok":false}});
    if id <= 0 || offset == usize::MAX || parts.next().is_some() {
        return failure();
    }
    let result: rusqlite::Result<Option<Vec<u8>>> = db
        .query_row(
            "SELECT m.data FROM moments_media m WHERE m.id=?1 AND m.complete=1 AND EXISTS(
            SELECT 1 FROM moments_post_images i JOIN moments_posts p ON p.id=i.post_id
            JOIN players owner ON owner.id=p.author AND owner.enabled=1 AND owner.deleted_at IS NULL
            WHERE i.media_id=m.id AND (p.visibility=1 OR p.author=?2 OR (p.visibility=3 AND EXISTS(
                SELECT 1 FROM social_friends f WHERE f.player_id=p.author AND f.friend_id=?2))))",
            params![id, actor],
            |r| r.get(0),
        )
        .optional();
    match result {
        Ok(Some(data)) if offset < data.len() => {
            let end = (offset + CHUNK_BYTES).min(data.len());
            json!({"__local_moments_media_chunk__":{
                "id":id,"offset":offset,"ok":true,"total":data.len(),"data":encode_hex(&data[offset..end])
            }})
        }
        Ok(_) => failure(),
        Err(error) => {
            eprintln!("community media storage error: {error}");
            failure()
        }
    }
}
