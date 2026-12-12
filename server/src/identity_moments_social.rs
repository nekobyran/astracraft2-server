//! Follow-list pages and notifications for local community interactions.
//!
//! Call `record_notice` in the same SQLite transaction as the interaction.
//! Existing databases start with an empty notification table; no historical
//! notices are inferred from old likes or comments.

use rusqlite::{Connection, params};
use serde::Serialize;

/// The client requests page zero first and advances after a full page.
const PAGE_SIZE: i64 = 20;

#[derive(Clone, Copy)]
pub(super) enum RelationKind {
    Following,
    Fans,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Relation {
    pub guid: i64,
    pub name: String,
    pub head_type_id: u32,
    pub head_frame: u32,
    /// This row's player follows the requesting player.
    pub has_follow: bool,
    /// The requesting player follows this row's player.
    pub is_fan: bool,
}

#[derive(Debug)]
pub(super) enum CommunityDataError {
    Storage(rusqlite::Error),
    MissingAppearance,
}

impl From<rusqlite::Error> for CommunityDataError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

pub(super) fn ensure_schema(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS moments_notifications (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             recipient INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
             actor INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
             notice_type INTEGER NOT NULL CHECK (notice_type IN (1, 2, 3)),
             post_id INTEGER NOT NULL REFERENCES moments_posts(id) ON DELETE CASCADE,
             comment_seq INTEGER NOT NULL,
             comment_str TEXT NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS moments_notifications_recipient
             ON moments_notifications(recipient, id);
         CREATE TABLE IF NOT EXISTS moments_notification_reads (
             notification_id INTEGER PRIMARY KEY
                 REFERENCES moments_notifications(id) ON DELETE CASCADE
         );",
    )
}

/// The native client increments its badge once per notification frame.
pub(super) fn unread_counts(
    connection: &Connection,
    recipient: i64,
) -> Result<Vec<(u8, u32)>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT n.notice_type, COUNT(*) FROM moments_notifications n
           JOIN players actor ON actor.id = n.actor AND actor.enabled = 1 AND actor.deleted_at IS NULL
           JOIN moments_posts p ON p.id = n.post_id
           LEFT JOIN moments_notification_reads r ON r.notification_id = n.id
          WHERE n.recipient = ?1 AND r.notification_id IS NULL AND
                (p.visibility = 1 OR p.author = ?1 OR
                 (p.visibility = 3 AND EXISTS(SELECT 1 FROM social_friends f
                    WHERE f.player_id = p.author AND f.friend_id = ?1)))
          GROUP BY n.notice_type ORDER BY n.notice_type",
    )?;
    let rows = statement.query_map([recipient], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

/// There are no community notices on a database whose community feature
/// has not been opened. Do not create community tables during sign-in.
pub(crate) fn unread_counts_if_initialized(
    connection: &Connection,
    recipient: i64,
) -> Result<Vec<(u8, u32)>, rusqlite::Error> {
    let initialized: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema
            WHERE type = 'table' AND name = 'moments_notifications')",
        [],
        |row| row.get(0),
    )?;
    if initialized {
        unread_counts(connection, recipient)
    } else {
        Ok(Vec::new())
    }
}

/// A notice request opens the corresponding client category and clears it.
pub(super) fn mark_read(
    connection: &Connection,
    recipient: i64,
    notice_types: &[u8],
) -> Result<(), rusqlite::Error> {
    for notice_type in notice_types {
        connection.execute(
            "INSERT OR IGNORE INTO moments_notification_reads(notification_id)
             SELECT n.id FROM moments_notifications n
             JOIN players actor ON actor.id = n.actor AND actor.enabled = 1 AND actor.deleted_at IS NULL
             JOIN moments_posts p ON p.id = n.post_id
             WHERE n.recipient = ?1 AND n.notice_type = ?2 AND
                   (p.visibility = 1 OR p.author = ?1 OR
                    (p.visibility = 3 AND EXISTS(SELECT 1 FROM social_friends f
                       WHERE f.player_id = p.author AND f.friend_id = ?1)))",
            params![recipient, notice_type],
        )?;
    }
    Ok(())
}

/// Fetch a zero-based page, using the same player and appearance data as the
/// existing local identity/social tables. Both relationship flags are relative
/// to `viewer`, even when another player's list is being inspected.
pub(super) fn relation_page(
    connection: &Connection,
    owner: i64,
    viewer: i64,
    page: u32,
    kind: RelationKind,
    default_avatar: Option<u32>,
    default_frame: Option<u32>,
) -> Result<Vec<Relation>, CommunityDataError> {
    // These fragments are fixed by the enum and never contain request text.
    let (join, filter) = match kind {
        RelationKind::Following => ("f.followed", "f.follower"),
        RelationKind::Fans => ("f.follower", "f.followed"),
    };
    let sql = format!(
        "SELECT p.id, p.name,
                COALESCE((SELECT e.type_id FROM player_equipped_items e
                           WHERE e.player_id = p.id AND e.kind = 'avatar'
                           ORDER BY e.slot LIMIT 1), NULLIF(s.head_type_id, 0), ?3),
                COALESCE((SELECT e.type_id FROM player_equipped_items e
                           WHERE e.player_id = p.id AND e.kind = 'avatar_frame'
                           ORDER BY e.slot LIMIT 1), NULLIF(s.head_frame, 0), ?4),
                EXISTS(SELECT 1 FROM moments_follows h WHERE h.follower = p.id AND h.followed = ?2),
                EXISTS(SELECT 1 FROM moments_follows h WHERE h.follower = ?2 AND h.followed = p.id)
           FROM moments_follows f
           JOIN players p ON p.id = {join} AND p.enabled = 1 AND p.deleted_at IS NULL
           LEFT JOIN social_profiles s ON s.player_id = p.id
          WHERE {filter} = ?1
          ORDER BY p.id LIMIT ?5 OFFSET ?6"
    );
    let mut statement = connection.prepare(&sql)?;
    let offset = i64::from(page) * PAGE_SIZE;
    let rows = statement.query_map(
        params![
            owner,
            viewer,
            default_avatar,
            default_frame,
            PAGE_SIZE,
            offset
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<u32>>(2)?,
                row.get::<_, Option<u32>>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, bool>(5)?,
            ))
        },
    )?;
    let mut result = Vec::new();
    for row in rows {
        let (guid, name, head_type_id, head_frame, has_follow, is_fan) = row?;
        result.push(Relation {
            guid,
            name,
            head_type_id: head_type_id.ok_or(CommunityDataError::MissingAppearance)?,
            head_frame: head_frame.ok_or(CommunityDataError::MissingAppearance)?,
            has_follow,
            is_fan,
        });
    }
    Ok(result)
}

#[derive(Clone, Copy)]
pub(super) enum NoticeKind {
    Like,
    Comment,
    Reply,
}

impl NoticeKind {
    pub fn value(self) -> u8 {
        match self {
            Self::Like => 1,
            Self::Comment => 2,
            Self::Reply => 3,
        }
    }
}

pub(super) struct NewNotice<'a> {
    pub recipient: i64,
    pub actor: i64,
    pub kind: NoticeKind,
    pub post_id: i64,
    /// Zero for likes; otherwise the actual newly created comment sequence.
    pub comment_seq: u32,
    pub comment_str: &'a str,
    pub created_at: i64,
}

/// Returns false for self-interactions, which do not produce a notification.
pub(super) fn record_notice(
    connection: &Connection,
    notice: NewNotice<'_>,
) -> Result<bool, rusqlite::Error> {
    if notice.recipient == notice.actor {
        return Ok(false);
    }
    connection.execute(
        "INSERT INTO moments_notifications
             (recipient, actor, notice_type, post_id, comment_seq, comment_str, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            notice.recipient,
            notice.actor,
            notice.kind.value(),
            notice.post_id,
            notice.comment_seq,
            notice.comment_str,
            notice.created_at,
        ],
    )?;
    Ok(true)
}

/// Remove the notice linked to a deleted comment in the same transaction.
pub(super) fn remove_comment_notices(
    connection: &Connection,
    post_id: i64,
    comment_seq: u32,
) -> Result<(), rusqlite::Error> {
    connection.execute(
        "DELETE FROM moments_notifications
          WHERE post_id = ?1 AND comment_seq = ?2 AND notice_type IN (2, 3)",
        params![post_id, comment_seq],
    )?;
    Ok(())
}

/// A real interaction that is still visible to the receiving player.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Notice {
    pub name: String,
    pub guid: i64,
    pub notice_type: u8,
    pub comment_str: String,
    pub msg_content: String,
    pub msg_id: String,
    pub comment_seq: u32,
    pub time: i64,
}

/// Returns stored interactions for the requested types. It never backfills
/// rows from current likes or comments, which would invent past events.
pub(super) fn notices(
    connection: &Connection,
    recipient: i64,
    notice_types: &[u8],
) -> Result<Vec<Notice>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT actor.name, n.actor, n.notice_type, n.comment_str, p.content,
                n.post_id, n.comment_seq, n.created_at
           FROM moments_notifications n
           JOIN players actor ON actor.id = n.actor AND actor.enabled = 1 AND actor.deleted_at IS NULL
           JOIN moments_posts p ON p.id = n.post_id
          WHERE n.recipient = ?1 AND
                (p.visibility = 1 OR p.author = ?1 OR
                 (p.visibility = 3 AND EXISTS(SELECT 1 FROM social_friends f
                    WHERE f.player_id = p.author AND f.friend_id = ?1)))
          ORDER BY n.id DESC",
    )?;
    let rows = statement.query_map([recipient], |row| {
        let post_id: i64 = row.get(5)?;
        Ok(Notice {
            name: row.get(0)?,
            guid: row.get(1)?,
            notice_type: row.get(2)?,
            comment_str: row.get(3)?,
            msg_content: row.get(4)?,
            msg_id: post_id.to_string(),
            comment_seq: row.get(6)?,
            time: row.get(7)?,
        })
    })?;
    let mut result = Vec::new();
    for row in rows {
        let notice = row?;
        if notice_types.contains(&notice.notice_type) {
            result.push(notice);
        }
    }
    Ok(result)
}
