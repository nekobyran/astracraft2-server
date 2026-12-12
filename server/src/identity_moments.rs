//! Local community persistence and client request handling.

#[path = "identity_moments_media.rs"]
mod media;

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug)]
pub(super) enum MomentsError {
    Storage(rusqlite::Error),
    Social(crate::social::SocialError),
    NotFound,
    Forbidden,
    InvalidInput,
}

impl From<rusqlite::Error> for MomentsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Visibility {
    Public,
    Friends,
    Private,
}

impl Visibility {
    fn value(self) -> i64 {
        match self {
            Self::Public => 1,
            Self::Private => 2,
            Self::Friends => 3,
        }
    }

    fn from_client(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Public),
            2 => Some(Self::Private),
            3 => Some(Self::Friends),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Timeline {
    Public,
    Hot,
    Following,
    Author(i64),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Post {
    pub id: i64,
    pub author: i64,
    pub content: String,
    pub created_at: i64,
    pub visibility: Visibility,
    pub comments_allowed: bool,
    pub reposts_allowed: bool,
    pub like_count: i64,
    pub comment_count: i64,
    pub liked: bool,
}

pub(super) struct NewPost<'a> {
    pub author: i64,
    pub content: &'a str,
    pub created_at: i64,
    pub visibility: Visibility,
    pub comments_allowed: bool,
    pub reposts_allowed: bool,
}

pub(super) struct MomentsStore {
    connection: Connection,
    default_avatar: Option<u32>,
    default_frame: Option<u32>,
}

impl MomentsStore {
    pub fn open(path: &Path) -> Result<Self, MomentsError> {
        // Friend-only posts use the same relationship as the existing social
        // feature; following an author alone does not grant this permission.
        crate::social::SocialStore::open(path).map_err(MomentsError::Social)?;
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS moments_posts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 author INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
                 content TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 visibility INTEGER NOT NULL CHECK (visibility IN (1, 2, 3)),
                 comments_allowed INTEGER NOT NULL CHECK (comments_allowed IN (0, 1)),
                 reposts_allowed INTEGER NOT NULL CHECK (reposts_allowed IN (0, 1)),
                 next_comment_seq INTEGER NOT NULL DEFAULT 1
             );
             CREATE TABLE IF NOT EXISTS moments_follows (
                 follower INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
                 followed INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
                 PRIMARY KEY (follower, followed),
                 CHECK (follower <> followed)
             );
             CREATE TABLE IF NOT EXISTS moments_likes (
                 post_id INTEGER NOT NULL REFERENCES moments_posts(id) ON DELETE CASCADE,
                 player_id INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
                 PRIMARY KEY (post_id, player_id)
             );
             CREATE TABLE IF NOT EXISTS moments_comments (
                 post_id INTEGER NOT NULL REFERENCES moments_posts(id) ON DELETE CASCADE,
                 seq INTEGER NOT NULL,
                 author INTEGER NOT NULL REFERENCES players(id) ON DELETE CASCADE,
                 reply_seq INTEGER NOT NULL,
                 content TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 PRIMARY KEY (post_id, seq)
             );
             CREATE INDEX IF NOT EXISTS moments_posts_author ON moments_posts(author, id);
             CREATE INDEX IF NOT EXISTS moments_follows_followed ON moments_follows(followed, follower);",
        )?;
        super::identity_moments_social::ensure_schema(&connection)?;
        media::ensure_schema(&connection)?;
        Ok(Self {
            connection,
            default_avatar: None,
            default_frame: None,
        })
    }

    fn with_defaults(mut self, avatar: Option<u32>, frame: Option<u32>) -> Self {
        self.default_avatar = avatar;
        self.default_frame = frame;
        self
    }

    pub fn publish(&self, post: NewPost<'_>) -> Result<i64, MomentsError> {
        self.publish_with_media(post, &[], None)
    }

    fn publish_with_media(
        &self,
        post: NewPost<'_>,
        images: &[String],
        source: Option<i64>,
    ) -> Result<i64, MomentsError> {
        if post.content.trim().is_empty() && images.is_empty() && source.is_none() {
            return Err(MomentsError::InvalidInput);
        }
        if images.len() > 9 {
            return Err(MomentsError::InvalidInput);
        }
        if let Some(source_id) = source {
            let original = self.post(post.author, source_id)?;
            if original.visibility != Visibility::Public || !original.reposts_allowed {
                return Err(MomentsError::Forbidden);
            }
        }
        let mut image_ids = Vec::with_capacity(images.len());
        for image in images {
            let id = media::owned_complete_id(&self.connection, post.author, image)?
                .ok_or(MomentsError::InvalidInput)?;
            if image_ids.contains(&id) {
                return Err(MomentsError::InvalidInput);
            }
            image_ids.push(id);
        }
        let tx = self.connection.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO moments_posts
                 (author, content, created_at, visibility, comments_allowed, reposts_allowed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                post.author,
                post.content,
                post.created_at,
                post.visibility.value(),
                post.comments_allowed,
                post.reposts_allowed
            ],
        )?;
        let id = tx.last_insert_rowid();
        if let Some(source_id) = source {
            tx.execute(
                "INSERT INTO moments_reposts(post_id, source_id) VALUES (?1, ?2)",
                params![id, source_id],
            )?;
        }
        for (position, image_id) in image_ids.into_iter().enumerate() {
            tx.execute(
                "INSERT INTO moments_post_images(post_id, position, media_id) VALUES (?1, ?2, ?3)",
                params![id, position as i64, image_id],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    pub fn post(&self, viewer: i64, post_id: i64) -> Result<Post, MomentsError> {
        let mut posts = self.query_posts_inner(viewer, 3, 0, None, Some(post_id), false, 1)?;
        posts.pop().ok_or(MomentsError::NotFound)
    }

    /// The cursor is exclusive. Up returns newer posts; down returns older posts.
    pub fn timeline(
        &self,
        viewer: i64,
        timeline: Timeline,
        cursor: Option<i64>,
        up: bool,
        limit: u32,
    ) -> Result<Vec<Post>, MomentsError> {
        let (kind, author) = match timeline {
            Timeline::Public => (0, 0),
            Timeline::Hot => (4, 0),
            Timeline::Following => (1, 0),
            Timeline::Author(author) => (2, author),
        };
        self.query_posts_inner(viewer, kind, author, cursor, None, up, limit)
    }

    fn query_posts_inner(
        &self,
        viewer: i64,
        kind: i64,
        author: i64,
        cursor: Option<i64>,
        exact: Option<i64>,
        up: bool,
        limit: u32,
    ) -> Result<Vec<Post>, MomentsError> {
        let mut stmt = self.connection.prepare(
            "WITH visible AS (
             SELECT p.id, p.author, p.content, p.created_at, p.visibility,
                    p.comments_allowed, p.reposts_allowed,
                    (SELECT COUNT(*) FROM moments_likes l WHERE l.post_id = p.id) AS like_count,
                    (SELECT COUNT(*) FROM moments_comments c WHERE c.post_id = p.id) AS comment_count,
                    EXISTS(SELECT 1 FROM moments_likes l
                           WHERE l.post_id = p.id AND l.player_id = ?1) AS liked
               FROM moments_posts p JOIN players owner ON owner.id = p.author
                    AND owner.enabled = 1 AND owner.deleted_at IS NULL
              WHERE (p.visibility = 1 OR p.author = ?1 OR
                    (p.visibility = 3 AND EXISTS(SELECT 1 FROM social_friends f
                         WHERE f.player_id = p.author AND f.friend_id = ?1)))
                AND (?2 = 3 OR (?2 IN (0, 4) AND p.visibility = 1) OR (?2 = 1 AND EXISTS(SELECT 1 FROM moments_follows f
                       WHERE f.follower = ?1 AND f.followed = p.author)) OR
                     (?2 = 2 AND p.author = ?3))
             ), ranked AS (
                 SELECT *, like_count + comment_count AS heat FROM visible
             )
             SELECT id, author, content, created_at, visibility, comments_allowed,
                    reposts_allowed, like_count, comment_count, liked
               FROM ranked
              WHERE (?5 IS NULL OR id = ?5)
                AND (?4 IS NULL OR
                     (?2 <> 4 AND ((?7 = 0 AND id < ?4) OR (?7 = 1 AND id > ?4))) OR
                     (?2 = 4 AND (
                       (?7 = 0 AND (heat < (SELECT heat FROM ranked WHERE id = ?4) OR
                          (heat = (SELECT heat FROM ranked WHERE id = ?4) AND id < ?4))) OR
                       (?7 = 1 AND (heat > (SELECT heat FROM ranked WHERE id = ?4) OR
                          (heat = (SELECT heat FROM ranked WHERE id = ?4) AND id > ?4))))))
              ORDER BY CASE WHEN ?2 = 4 AND ?7 = 1 AND ?4 IS NOT NULL THEN heat END ASC,
                       CASE WHEN ?2 = 4 THEN heat END DESC,
                       CASE WHEN ?7 = 1 AND ?4 IS NOT NULL THEN id END ASC,
                       id DESC LIMIT ?6",
        )?;
        let rows = stmt.query_map(
            params![viewer, kind, author, cursor, exact, limit.min(20), up],
            |row| {
                Ok(Post {
                    id: row.get(0)?,
                    author: row.get(1)?,
                    content: row.get(2)?,
                    created_at: row.get(3)?,
                    visibility: match row.get::<_, i64>(4)? {
                        2 => Visibility::Private,
                        1 => Visibility::Public,
                        3 => Visibility::Friends,
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    },
                    comments_allowed: row.get(5)?,
                    reposts_allowed: row.get(6)?,
                    like_count: row.get(7)?,
                    comment_count: row.get(8)?,
                    liked: row.get(9)?,
                })
            },
        )?;
        let mut posts = rows.collect::<Result<Vec<_>, _>>()?;
        if up && cursor.is_some() {
            posts.reverse();
        }
        Ok(posts)
    }

    pub fn remove_post(&self, actor: i64, post_id: i64) -> Result<(), MomentsError> {
        let author = self.post_author(post_id)?;
        if author != actor {
            return Err(MomentsError::Forbidden);
        }
        self.connection
            .execute("DELETE FROM moments_posts WHERE id = ?1", [post_id])?;
        Ok(())
    }

    pub fn set_follow(
        &self,
        follower: i64,
        followed: i64,
        follow: bool,
    ) -> Result<(), MomentsError> {
        if follower == followed {
            return Err(MomentsError::InvalidInput);
        }
        let exists = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM players WHERE id = ?1 AND enabled = 1 AND deleted_at IS NULL)",
            [followed],
            |row| row.get::<_, bool>(0),
        )?;
        if !exists {
            return Err(MomentsError::NotFound);
        }
        if follow {
            self.connection.execute(
                "INSERT OR IGNORE INTO moments_follows(follower, followed) VALUES (?1, ?2)",
                params![follower, followed],
            )?;
        } else {
            self.connection.execute(
                "DELETE FROM moments_follows WHERE follower = ?1 AND followed = ?2",
                params![follower, followed],
            )?;
        }
        Ok(())
    }

    pub fn follows(&self, player: i64, fans: bool) -> Result<Vec<i64>, MomentsError> {
        let sql = if fans {
            "SELECT follower FROM moments_follows WHERE followed = ?1 ORDER BY follower"
        } else {
            "SELECT followed FROM moments_follows WHERE follower = ?1 ORDER BY followed"
        };
        let mut stmt = self.connection.prepare(sql)?;
        let rows = stmt.query_map([player], |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn likes(&self, post_id: i64) -> Result<Vec<i64>, MomentsError> {
        let mut stmt = self
            .connection
            .prepare("SELECT player_id FROM moments_likes WHERE post_id = ?1 ORDER BY player_id")?;
        let rows = stmt.query_map([post_id], |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn player_info(&self, player: i64) -> Result<serde_json::Value, MomentsError> {
        let (name, head_type_id, head_frame): (String, Option<i64>, Option<i64>) = self
            .connection
            .query_row(
                "SELECT p.name,
                        COALESCE((SELECT e.type_id FROM player_equipped_items e
                                   WHERE e.player_id = p.id AND e.kind = 'avatar'
                                   ORDER BY e.slot LIMIT 1), NULLIF(s.head_type_id, 0), ?2),
                        COALESCE((SELECT e.type_id FROM player_equipped_items e
                                   WHERE e.player_id = p.id AND e.kind = 'avatar_frame'
                                   ORDER BY e.slot LIMIT 1), NULLIF(s.head_frame, 0), ?3)
                   FROM players p LEFT JOIN social_profiles s ON s.player_id = p.id
                  WHERE p.id = ?1 AND p.enabled = 1 AND p.deleted_at IS NULL",
                params![player, self.default_avatar, self.default_frame],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .ok_or(MomentsError::NotFound)?;
        let head_type_id = head_type_id.ok_or(MomentsError::InvalidInput)?;
        let head_frame = head_frame.ok_or(MomentsError::InvalidInput)?;
        Ok(serde_json::json!({
            "name": name,
            "head_type_id": head_type_id,
            "head_frame": head_frame,
            "follow_cnt": self.follows(player, false)?.len(),
            "fans_cnt": self.follows(player, true)?.len(),
            "sign": ""
        }))
    }

    fn post_json(&self, viewer: i64, post: &Post) -> Result<serde_json::Value, MomentsError> {
        let mut player_infos = serde_json::Map::new();
        player_infos.insert(post.author.to_string(), self.player_info(post.author)?);
        let source = media::repost_source(&self.connection, post.id)?;
        let (repost_count, has_repost) = media::repost_stats(&self.connection, viewer, post.id)?;
        let images = media::post_images(&self.connection, post.id)?;
        Ok(serde_json::json!({
            "msg_id": post.id.to_string(),
            "player_guid": post.author,
            "player_infos": player_infos,
            "content": post.content,
            "timestamp": post.created_at,
            "images": images,
            "video_url": "",
            "thumbnail_url": "",
            "tag_ids": [],
            "blueprint_share_id": 0,
            "party_id": 0,
            "has_give_like": post.liked,
            "like_guids": self.likes(post.id)?,
            "like_cnt": post.like_count,
            "comment_cnt": post.comment_count,
            "repost_cnt": repost_count,
            "has_repost": has_repost,
            "repost_source": source.map(|id| id.to_string()).unwrap_or_default(),
            "comments": {},
            "see_type": post.visibility.value(),
            "can_comment": post.comments_allowed,
            "can_repeat": post.reposts_allowed
        }))
    }

    fn set_like_at(
        &mut self,
        actor: i64,
        post_id: i64,
        like: bool,
        created_at: i64,
    ) -> Result<(i64, Option<i64>), MomentsError> {
        use super::identity_moments_social::{NewNotice, NoticeKind, record_notice};
        let post = self.post(actor, post_id)?;
        let tx = self.connection.transaction()?;
        let mut recipient = None;
        if like {
            let changed = tx.execute(
                "INSERT OR IGNORE INTO moments_likes(post_id, player_id) VALUES (?1, ?2)",
                params![post_id, actor],
            )?;
            if changed == 1
                && record_notice(
                    &tx,
                    NewNotice {
                        recipient: post.author,
                        actor,
                        kind: NoticeKind::Like,
                        post_id,
                        comment_seq: 0,
                        comment_str: "",
                        created_at,
                    },
                )?
            {
                recipient = Some(post.author);
            }
        } else {
            tx.execute(
                "DELETE FROM moments_likes WHERE post_id = ?1 AND player_id = ?2",
                params![post_id, actor],
            )?;
        }
        let count = tx.query_row(
            "SELECT COUNT(*) FROM moments_likes WHERE post_id = ?1",
            [post_id],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok((count, recipient))
    }

    fn add_comment_with_notice(
        &mut self,
        actor: i64,
        post_id: i64,
        reply_seq: i64,
        content: &str,
        created_at: i64,
    ) -> Result<(i64, Option<(i64, u8)>), MomentsError> {
        use super::identity_moments_social::{NewNotice, NoticeKind, record_notice};
        if content.trim().is_empty() || reply_seq < 0 {
            return Err(MomentsError::InvalidInput);
        }
        let post = self.post(actor, post_id)?;
        if !post.comments_allowed {
            return Err(MomentsError::Forbidden);
        }
        let tx = self.connection.transaction()?;
        let (recipient, kind) = if reply_seq != 0 {
            let author = tx
                .query_row(
                    "SELECT author FROM moments_comments WHERE post_id = ?1 AND seq = ?2",
                    params![post_id, reply_seq],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .ok_or(MomentsError::NotFound)?;
            (author, NoticeKind::Reply)
        } else {
            (post.author, NoticeKind::Comment)
        };
        let seq: i64 = tx.query_row(
            "SELECT next_comment_seq FROM moments_posts WHERE id = ?1",
            [post_id],
            |row| row.get(0),
        )?;
        let encoded_seq = u32::try_from(seq).map_err(|_| MomentsError::InvalidInput)?;
        tx.execute(
            "UPDATE moments_posts SET next_comment_seq = next_comment_seq + 1 WHERE id = ?1",
            [post_id],
        )?;
        tx.execute(
            "INSERT INTO moments_comments(post_id, seq, author, reply_seq, content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![post_id, seq, actor, reply_seq, content, created_at],
        )?;
        let notified = record_notice(
            &tx,
            NewNotice {
                recipient,
                actor,
                kind,
                post_id,
                comment_seq: encoded_seq,
                comment_str: content,
                created_at,
            },
        )?;
        tx.commit()?;
        Ok((seq, notified.then_some((recipient, kind.value()))))
    }

    /// Type 0 refreshes one comment, type 1 pages roots, and type 2 pages a floor.
    fn comments_json(
        &self,
        viewer: i64,
        post_id: i64,
        base_seq: u32,
        find_type: u32,
        reply_seq: u32,
    ) -> Result<serde_json::Value, MomentsError> {
        self.post(viewer, post_id)?;
        let mut stmt = self.connection.prepare(
            "WITH RECURSIVE tree(seq, root) AS (
                SELECT seq, seq FROM moments_comments WHERE post_id = ?1 AND reply_seq = 0
                UNION ALL
                SELECT c.seq, tree.root FROM moments_comments c JOIN tree ON c.reply_seq = tree.seq
                 WHERE c.post_id = ?1
             ), root_page AS (
                SELECT seq FROM moments_comments
                 WHERE post_id = ?1 AND reply_seq = 0 AND seq > ?2 ORDER BY seq LIMIT 20
             ), preview AS (
                SELECT seq, ROW_NUMBER() OVER (PARTITION BY root ORDER BY seq) AS position
                  FROM tree WHERE seq <> root AND root IN (SELECT seq FROM root_page)
             )
             SELECT c.seq, c.author, CASE WHEN c.reply_seq = 0 THEN 0 ELSE tree.root END,
                    c.content, COALESCE(parent.author, 0),
                    CASE WHEN c.reply_seq = 0 THEN
                        (SELECT COUNT(*) - 1 FROM tree replies WHERE replies.root = c.seq)
                         ELSE 0 END
               FROM tree JOIN moments_comments c ON c.post_id = ?1 AND c.seq = tree.seq
               LEFT JOIN moments_comments parent ON parent.post_id = ?1 AND parent.seq = c.reply_seq
              WHERE (?3 = 0 AND c.seq = ?2 + 1)
                 OR (?3 = 1 AND (c.seq IN (SELECT seq FROM root_page) OR
                                 c.seq IN (SELECT seq FROM preview WHERE position <= 3)))
                 OR (?3 = 2 AND tree.root = ?4 AND c.seq <> tree.root AND c.seq > ?2)
              ORDER BY c.seq LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![
                post_id,
                base_seq,
                find_type,
                reply_seq,
                if find_type == 1 { 80 } else { 20 }
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                ))
            },
        )?;
        let mut players = serde_json::Map::new();
        let mut comments = Vec::new();
        for row in rows {
            let (seq, author, root, content, reply_guid, reply_count) = row?;
            players.insert(author.to_string(), self.player_info(author)?);
            if reply_guid != 0 {
                players.insert(reply_guid.to_string(), self.player_info(reply_guid)?);
            }
            comments.push(serde_json::json!({
                "comment_seq": seq,
                "src_guid": author,
                "reply_guid": reply_guid,
                "reply_seq": root,
                "content": content,
                "reply_num": reply_count,
            }));
        }
        Ok(serde_json::json!({
            "comments": comments,
            "players": players,
        }))
    }

    pub fn remove_comment(
        &mut self,
        actor: i64,
        post_id: i64,
        seq: i64,
    ) -> Result<(), MomentsError> {
        let post_author = self.post_author(post_id)?;
        let (comment_author, parent): (i64, i64) = self
            .connection
            .query_row(
                "SELECT author, reply_seq FROM moments_comments WHERE post_id = ?1 AND seq = ?2",
                params![post_id, seq],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or(MomentsError::NotFound)?;
        if actor != post_author && actor != comment_author {
            return Err(MomentsError::Forbidden);
        }
        let tx = self.connection.transaction()?;
        // Keep direct replies in the same visible floor when their parent is
        // removed; replies to a removed root become independent roots.
        tx.execute(
            "UPDATE moments_comments SET reply_seq = ?3 WHERE post_id = ?1 AND reply_seq = ?2",
            params![post_id, seq, parent],
        )?;
        tx.execute(
            "DELETE FROM moments_comments WHERE post_id = ?1 AND seq = ?2",
            params![post_id, seq],
        )?;
        let seq = u32::try_from(seq).map_err(|_| MomentsError::InvalidInput)?;
        super::identity_moments_social::remove_comment_notices(&tx, post_id, seq)?;
        tx.commit()?;
        Ok(())
    }

    fn post_author(&self, post_id: i64) -> Result<i64, MomentsError> {
        self.connection
            .query_row(
                "SELECT author FROM moments_posts WHERE id = ?1",
                [post_id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(MomentsError::NotFound)
    }
}

fn moments_error(error: MomentsError) -> super::IdentityError {
    match error {
        MomentsError::Storage(error) => eprintln!("community storage error: {error}"),
        MomentsError::Social(error) => eprintln!("community social error: {error}"),
        MomentsError::NotFound => eprintln!("community reference not found"),
        MomentsError::Forbidden => eprintln!("community operation forbidden"),
        MomentsError::InvalidInput => eprintln!("community data unavailable or invalid"),
    }
    super::IdentityError::Protocol
}

fn encoded_string(value: &[u8]) -> Result<Vec<u8>, super::IdentityError> {
    crate::fields::encode_string(value).map_err(|_| super::IdentityError::Protocol)
}

fn source_frames(
    store: &MomentsStore,
    viewer: i64,
    posts: &[Post],
) -> Result<Vec<crate::wire::ClearFrame>, super::IdentityError> {
    let mut sources = std::collections::BTreeMap::new();
    let mut pending = Vec::new();
    for post in posts {
        if let Some(id) = media::repost_source(&store.connection, post.id).map_err(moments_error)? {
            pending.push(id);
        }
    }
    while let Some(id) = pending.pop() {
        if sources.contains_key(&id) || sources.len() >= 64 {
            continue;
        }
        match store.post(viewer, id) {
            Ok(post) => {
                if let Some(parent) =
                    media::repost_source(&store.connection, id).map_err(moments_error)?
                {
                    pending.push(parent);
                }
                sources.insert(id, post);
            }
            Err(MomentsError::NotFound) => {}
            Err(error) => return Err(moments_error(error)),
        }
    }
    sources
        .into_values()
        .map(|post| {
            let data = store
                .post_json(viewer, &post)
                .map_err(moments_error)?
                .to_string();
            super::response(3104, encoded_string(data.as_bytes())?)
        })
        .collect()
}

fn community_data_error(
    error: super::identity_moments_social::CommunityDataError,
) -> super::IdentityError {
    match error {
        super::identity_moments_social::CommunityDataError::Storage(error) => {
            eprintln!("community relationship storage error: {error}");
        }
        super::identity_moments_social::CommunityDataError::MissingAppearance => {
            eprintln!("community relationship appearance unavailable");
        }
    }
    super::IdentityError::Protocol
}

impl super::IdentityCore {
    fn ensure_moments(&mut self) -> Result<&mut MomentsStore, super::IdentityError> {
        use crate::catalog::ItemKind;
        if self.moments.is_none() {
            let avatar = self
                .catalog
                .items()
                .iter()
                .find(|item| item.kind == ItemKind::Avatar)
                .map(|item| item.type_id);
            let frame = self
                .catalog
                .items()
                .iter()
                .find(|item| item.kind == ItemKind::AvatarFrame)
                .map(|item| item.type_id);
            self.moments = Some(
                MomentsStore::open(self.store.path())
                    .map_err(moments_error)?
                    .with_defaults(avatar, frame),
            );
        }
        Ok(self.moments.as_mut().expect("initialized above"))
    }

    pub(super) fn game_moments_unread_frames(
        &self,
        player: crate::players::PlayerId,
    ) -> Result<Vec<crate::wire::ClearFrame>, super::IdentityError> {
        let unread = self.store.community_unread_counts(player)
            .map_err(MomentsError::Storage)
            .map_err(moments_error)?;
        let mut frames = Vec::new();
        for (kind, count) in unread {
            let body = encoded_string(
                serde_json::json!({"notice_type": kind})
                    .to_string()
                    .as_bytes(),
            )?;
            for _ in 0..count.min(99) {
                frames.push(super::response(3114, body.clone())?);
            }
        }
        Ok(frames)
    }

    pub(super) fn game_moments_message(
        &mut self,
        game: &super::GameSession,
        message_id: u16,
        payload: &[u8],
    ) -> Result<Option<Vec<crate::wire::ClearFrame>>, super::IdentityError> {
        use super::{IdentityError, Reader, response};
        use crate::fields;

        if !matches!(
            message_id,
            2520 | 2521
                | 2522
                | 2523
                | 2524
                | 2525
                | 2526
                | 2527
                | 2528
                | 2529
                | 2530
                | 2531
                | 2532
                | 2533
                | 2536
        ) {
            return Ok(None);
        }
        let store = self.ensure_moments()?;
        let actor = game.player.get();
        let mut input = Reader::new(payload);
        let mut live_notices = Vec::new();
        let mut prefix_frames = Vec::new();
        let (reply_id, reply) = match message_id {
            2520 => {
                let target = input.u64()?;
                input.finish()?;
                let player = i64::try_from(target).map_err(|_| IdentityError::Protocol)?;
                let info = store
                    .player_info(player)
                    .map_err(moments_error)?
                    .to_string();
                let mut body = fields::encode_u64(target);
                body.extend(encoded_string(info.as_bytes())?);
                (3101, body)
            }
            2521 => {
                let content =
                    String::from_utf8(input.string()?).map_err(|_| IdentityError::Protocol)?;
                let image_count = input.count()?;
                if image_count > input.remaining().len() {
                    return Err(IdentityError::Protocol);
                }
                let mut images = Vec::with_capacity(image_count);
                for _ in 0..image_count {
                    images.push(
                        String::from_utf8(input.string()?).map_err(|_| IdentityError::Protocol)?,
                    );
                }
                let blueprint = input.u64()?;
                let party = input.u64()?;
                let video = input.string()?;
                let thumbnail = input.string()?;
                let mentions = input.count()?;
                if mentions > input.remaining().len() / 8 {
                    return Err(IdentityError::Protocol);
                }
                for _ in 0..mentions {
                    input.u64()?;
                }
                let tags = input.count()?;
                if tags > input.remaining().len() / 8 {
                    return Err(IdentityError::Protocol);
                }
                for _ in 0..tags {
                    input.u64()?;
                }
                let repost_from = input.string()?;
                let visibility = input.u8()?;
                let comments = input.u8()?;
                let reposts = input.u8()?;
                input.finish()?;

                if let Some(request) = content.strip_prefix(media::UPLOAD_PREFIX) {
                    let result = media::upload(&store.connection, actor, request);
                    let ok = result.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                    let reply = format!("{}{}", media::UPLOAD_PREFIX, result);
                    let mut body = vec![u8::from(ok)];
                    body.extend(encoded_string(reply.as_bytes())?);
                    return Ok(Some(vec![response(3102, body)?]));
                }
                // Other media and references still need their own original contracts.
                let unsupported = blueprint != 0
                    || party != 0
                    || !video.is_empty()
                    || !thumbnail.is_empty()
                    || mentions != 0
                    || tags != 0
                    || comments > 1
                    || reposts > 1;
                let visibility = Visibility::from_client(visibility);
                let source = if repost_from.is_empty() {
                    Some(None)
                } else {
                    std::str::from_utf8(&repost_from)
                        .ok()
                        .and_then(|value| value.parse::<i64>().ok())
                        .filter(|value| *value > 0)
                        .map(Some)
                };
                let mut result = 0;
                let mut id = String::new();
                if !unsupported && let (Some(visibility), Some(source)) = (visibility, source) {
                    match store.player_info(actor) {
                        Ok(_) => {
                            let created_at = (super::unix_millis()? / 1000) as i64;
                            match store.publish_with_media(
                                NewPost {
                                    author: actor,
                                    content: &content,
                                    created_at,
                                    visibility,
                                    comments_allowed: comments == 1,
                                    reposts_allowed: reposts == 1,
                                },
                                &images,
                                source,
                            ) {
                                Ok(post_id) => {
                                    result = 1;
                                    id = post_id.to_string();
                                }
                                Err(
                                    MomentsError::NotFound
                                    | MomentsError::Forbidden
                                    | MomentsError::InvalidInput,
                                ) => {}
                                Err(error) => return Err(moments_error(error)),
                            }
                        }
                        Err(MomentsError::InvalidInput | MomentsError::NotFound) => {}
                        Err(error) => return Err(moments_error(error)),
                    }
                }
                let mut body = vec![result];
                body.extend(encoded_string(id.as_bytes())?);
                (3102, body)
            }
            2522 => {
                let message = input.string()?;
                input.finish()?;
                let id = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok());
                let success = match id.map(|id| store.remove_post(actor, id)) {
                    Some(Ok(())) => true,
                    None | Some(Err(MomentsError::NotFound | MomentsError::Forbidden)) => false,
                    Some(Err(error)) => return Err(moments_error(error)),
                };
                let mut body = fields::encode_u32(u32::from(success));
                body.extend(encoded_string(&message)?);
                (3124, body)
            }
            2523 => {
                let timeline_type = input.u8()?;
                let relative = input.u64()?;
                let base = input.string()?;
                let direction = input.u8()?;
                let if_local = input.u8()?;
                input.finish()?;
                let cursor = if base.is_empty() {
                    None
                } else {
                    let value = std::str::from_utf8(&base).map_err(|_| IdentityError::Protocol)?;
                    Some(value.parse::<i64>().map_err(|_| IdentityError::Protocol)?)
                };
                let timeline = match timeline_type {
                    1 => Timeline::Author(
                        i64::try_from(relative).map_err(|_| IdentityError::Protocol)?,
                    ),
                    2 if relative == actor as u64 => Timeline::Following,
                    2 => Timeline::Author(
                        i64::try_from(relative).map_err(|_| IdentityError::Protocol)?,
                    ),
                    3 => Timeline::Hot,
                    4 => Timeline::Public,
                    _ => return Err(IdentityError::Protocol),
                };
                if !matches!(direction, 1 | 2) || if_local > 1 {
                    return Err(IdentityError::Protocol);
                }
                let posts = store
                    .timeline(actor, timeline, cursor, direction == 1, 20)
                    .map_err(moments_error)?;
                let values = posts
                    .iter()
                    .map(|post| store.post_json(actor, post))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(moments_error)?;
                prefix_frames = source_frames(store, actor, &posts)?;
                let json = serde_json::to_vec(&values).map_err(|_| IdentityError::Protocol)?;
                let mut compressor =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                std::io::Write::write_all(&mut compressor, &json)
                    .map_err(|_| IdentityError::Protocol)?;
                let compressed = compressor.finish().map_err(|_| IdentityError::Protocol)?;
                let mut body = vec![timeline_type];
                body.extend(fields::encode_u64(relative));
                body.extend(encoded_string(&base)?);
                body.extend([direction, if_local]);
                body.extend(
                    fields::encode_bytes(&compressed).map_err(|_| IdentityError::Protocol)?,
                );
                (3103, body)
            }
            2524 => {
                let target = input.u64()?;
                let follow = input.u8()?;
                input.finish()?;
                if follow > 1 {
                    return Err(IdentityError::Protocol);
                }
                let result = match i64::try_from(target) {
                    Ok(target) => match store.set_follow(actor, target, follow == 1) {
                        Ok(()) => true,
                        Err(MomentsError::NotFound | MomentsError::InvalidInput) => false,
                        Err(error) => return Err(moments_error(error)),
                    },
                    Err(_) => false,
                };
                let mut body = fields::encode_u64(target);
                body.extend(fields::encode_u32(u32::from(result)));
                body.extend(fields::encode_u32(0));
                (if follow == 1 { 3109 } else { 3110 }, body)
            }
            2525 | 2531 => {
                use super::identity_moments_social::{RelationKind, relation_page};
                let target = input.u64()?;
                let page = input.u32()?;
                input.finish()?;
                let owner = i64::try_from(target).map_err(|_| IdentityError::Protocol)?;
                let kind = if message_id == 2525 {
                    RelationKind::Following
                } else {
                    RelationKind::Fans
                };
                let relations = relation_page(
                    &store.connection,
                    owner,
                    actor,
                    page,
                    kind,
                    store.default_avatar,
                    store.default_frame,
                )
                .map_err(community_data_error)?;
                let mut body = fields::encode_u64(target);
                body.extend(fields::encode_u32(page));
                body.extend(fields::encode_uleb32(relations.len()));
                for relation in relations {
                    body.extend(fields::encode_u64(
                        u64::try_from(relation.guid).map_err(|_| IdentityError::Protocol)?,
                    ));
                    body.extend(encoded_string(relation.name.as_bytes())?);
                    body.extend(fields::encode_u32(relation.head_type_id));
                    body.extend(fields::encode_u32(relation.head_frame));
                    body.push(u8::from(relation.has_follow));
                    body.push(u8::from(relation.is_fan));
                }
                (if message_id == 2525 { 3112 } else { 3113 }, body)
            }
            2526 => {
                let message = input.string()?;
                input.finish()?;
                if let Some(request) = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|value| value.strip_prefix(media::DOWNLOAD_PREFIX))
                {
                    let data = media::download(&store.connection, actor, request).to_string();
                    return Ok(Some(vec![response(
                        3104,
                        encoded_string(data.as_bytes())?,
                    )?]));
                }
                let id = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok());
                match id.map(|id| store.post(actor, id)) {
                    Some(Ok(post)) => {
                        prefix_frames = source_frames(store, actor, std::slice::from_ref(&post))?;
                        let data = store
                            .post_json(actor, &post)
                            .map_err(moments_error)?
                            .to_string();
                        (3104, encoded_string(data.as_bytes())?)
                    }
                    None | Some(Err(MomentsError::NotFound)) => (3127, encoded_string(&message)?),
                    Some(Err(error)) => return Err(moments_error(error)),
                }
            }
            2527 => {
                let message = input.string()?;
                let reply_seq = input.u32()?;
                let content =
                    String::from_utf8(input.string()?).map_err(|_| IdentityError::Protocol)?;
                input.finish()?;
                let id = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok());
                let created_at = (super::unix_millis()? / 1000) as i64;
                let seq = match id.map(|id| {
                    store.add_comment_with_notice(actor, id, reply_seq.into(), &content, created_at)
                }) {
                    Some(Ok((seq, notice))) => {
                        if let Some(notice) = notice {
                            live_notices.push(notice);
                        }
                        u32::try_from(seq).map_err(|_| IdentityError::Protocol)?
                    }
                    None
                    | Some(Err(
                        MomentsError::NotFound
                        | MomentsError::Forbidden
                        | MomentsError::InvalidInput,
                    )) => 0,
                    Some(Err(error)) => return Err(moments_error(error)),
                };
                let mut body = vec![u8::from(seq != 0)];
                body.extend(encoded_string(&message)?);
                body.extend(fields::encode_u32(seq));
                body.extend(fields::encode_u32(reply_seq));
                (3105, body)
            }
            2528 => {
                let message = input.string()?;
                let base_seq = input.u32()?;
                let find_type = input.u32()?;
                let reply_seq = input.u32()?;
                input.finish()?;
                if !matches!(find_type, 0..=2) {
                    return Ok(None);
                }
                let id = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .ok_or(IdentityError::Protocol)?;
                let data = store
                    .comments_json(actor, id, base_seq, find_type, reply_seq)
                    .map_err(moments_error)?
                    .to_string();
                let mut body = encoded_string(&message)?;
                body.extend(fields::encode_u32(base_seq));
                body.extend(encoded_string(data.as_bytes())?);
                (3106, body)
            }
            2529 | 2530 => {
                let message = input.string()?;
                input.finish()?;
                let id = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok());
                let Some(id) = id else {
                    eprintln!("community like rejected: invalid post id");
                    return Ok(Some(Vec::new()));
                };
                let post = match store.post(actor, id) {
                    Ok(post) => post,
                    Err(MomentsError::NotFound) => {
                        eprintln!("community like rejected: post not found");
                        return Ok(Some(Vec::new()));
                    }
                    Err(error) => return Err(moments_error(error)),
                };
                let like = message_id == 2529;
                if post.liked == like {
                    // The client updates its cached count when it receives a
                    // success frame; repeating one without a change would
                    // make that cache diverge from SQLite.
                    eprintln!("community like ignored: state already current");
                    return Ok(Some(Vec::new()));
                }
                let created_at = (super::unix_millis()? / 1000) as i64;
                let (count, recipient) = store
                    .set_like_at(actor, id, like, created_at)
                    .map_err(moments_error)?;
                if let Some(recipient) = recipient {
                    live_notices.push((recipient, 1));
                }
                let mut body = encoded_string(&message)?;
                body.extend(fields::encode_u32(
                    u32::try_from(count).map_err(|_| IdentityError::Protocol)?,
                ));
                (if like { 3107 } else { 3108 }, body)
            }
            2532 => {
                let count = input.count()?;
                if count > 16 {
                    return Err(IdentityError::Protocol);
                }
                let mut notice_types = Vec::with_capacity(count);
                for _ in 0..count {
                    notice_types.push(input.u8()?);
                }
                input.finish()?;
                let entries = super::identity_moments_social::notices(
                    &store.connection,
                    actor,
                    &notice_types,
                )
                .map_err(MomentsError::Storage)
                .map_err(moments_error)?;
                let json = serde_json::to_string(&entries).map_err(|_| IdentityError::Protocol)?;
                let mut body = encoded_string(json.as_bytes())?;
                body.extend(fields::encode_uleb32(notice_types.len()));
                body.extend(&notice_types);
                super::identity_moments_social::mark_read(&store.connection, actor, &notice_types)
                    .map_err(MomentsError::Storage)
                    .map_err(moments_error)?;
                (3115, body)
            }
            2533 => {
                let message = input.string()?;
                let seq = input.u32()?;
                input.finish()?;
                let id = std::str::from_utf8(&message)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok());
                let success = match id.map(|id| store.remove_comment(actor, id, seq.into())) {
                    Some(Ok(())) => true,
                    None | Some(Err(MomentsError::NotFound | MomentsError::Forbidden)) => false,
                    Some(Err(error)) => return Err(moments_error(error)),
                };
                let mut body = fields::encode_u32(u32::from(success));
                body.extend(encoded_string(&message)?);
                body.extend(fields::encode_u32(seq));
                (3123, body)
            }
            2536 => {
                input.finish()?;
                let following = store.follows(actor, false).map_err(moments_error)?;
                let mut body = fields::encode_uleb32(following.len());
                for guid in following {
                    body.extend(fields::encode_u64(
                        u64::try_from(guid).map_err(|_| IdentityError::Protocol)?,
                    ));
                }
                (3116, body)
            }
            _ => unreachable!(),
        };
        let mut frames = prefix_frames;
        frames.push(response(reply_id, reply)?);
        for (recipient, kind) in live_notices {
            let payload = serde_json::json!({"notice_type": kind}).to_string();
            let mut body =
                crate::wire::encode_message_id(3114).map_err(|_| IdentityError::Protocol)?;
            body.extend(encoded_string(payload.as_bytes())?);
            let outbound = vec![crate::social::Outbound::new(
                u64::try_from(recipient).map_err(|_| IdentityError::Protocol)?,
                body,
            )];
            frames.extend(self.relay_outbound(actor as u64, outbound)?);
        }
        Ok(Some(frames))
    }
}
