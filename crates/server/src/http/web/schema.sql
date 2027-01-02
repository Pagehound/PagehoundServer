-- Web and native state. Core v5 is installed before these views.
BEGIN IMMEDIATE;
-- Only new Pagehound sign-ins opt in. A refresh or listener login never does.
CREATE TABLE IF NOT EXISTS native_devices(
 login TEXT PRIMARY KEY REFERENCES logins ON DELETE CASCADE
) STRICT;
CREATE TABLE IF NOT EXISTS native_tools(
 parent TEXT PRIMARY KEY REFERENCES native_devices(login) ON DELETE CASCADE,
 id TEXT NOT NULL UNIQUE, ticket TEXT UNIQUE, deadline INTEGER NOT NULL,
 child TEXT UNIQUE REFERENCES logins ON DELETE CASCADE,
 CHECK((child IS NULL) != (ticket IS NULL))
) STRICT;
CREATE TRIGGER IF NOT EXISTS drop_tools_login AFTER DELETE ON native_tools
 WHEN OLD.child IS NOT NULL BEGIN
 DELETE FROM logins WHERE id=OLD.child;
END;
-- Count a device once, even with an advanced tool open.
CREATE VIEW IF NOT EXISTS account_devices AS
 SELECT l.*,d.login IS NOT NULL AS native,t.child AS browser
 FROM logins l LEFT JOIN native_devices d ON l.id=d.login
 LEFT JOIN native_tools t ON t.parent=l.id
 WHERE NOT EXISTS (SELECT 1 FROM native_tools t WHERE t.child=l.id);
CREATE TABLE IF NOT EXISTS reading (
 user TEXT REFERENCES users, item TEXT REFERENCES items, spine INTEGER NOT NULL, paragraph INTEGER NOT NULL,
 revision INTEGER NOT NULL, updated INTEGER NOT NULL, finished INTEGER NOT NULL,
 PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE IF NOT EXISTS ratings (
 user TEXT REFERENCES users ON DELETE CASCADE, item TEXT REFERENCES items ON DELETE CASCADE,
 stars INTEGER NOT NULL CHECK(stars BETWEEN 1 AND 5), updated INTEGER NOT NULL,
 PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE IF NOT EXISTS marks (
 id TEXT PRIMARY KEY, user TEXT NOT NULL REFERENCES users, item TEXT NOT NULL REFERENCES items,
 label TEXT NOT NULL, seconds REAL NOT NULL, spine INTEGER NOT NULL, paragraph INTEGER NOT NULL, added INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS personal_marks ON marks(user,item,added);
CREATE TABLE IF NOT EXISTS collections (
 id TEXT PRIMARY KEY, user TEXT NOT NULL REFERENCES users, name TEXT NOT NULL,
 UNIQUE(user,name)
) STRICT;
CREATE TABLE IF NOT EXISTS membership (
 collection TEXT REFERENCES collections ON DELETE CASCADE, item TEXT REFERENCES items, added INTEGER NOT NULL,
 PRIMARY KEY(collection,item)
) STRICT;
CREATE TABLE IF NOT EXISTS pairs(
 ebook TEXT PRIMARY KEY REFERENCES items, audio TEXT NOT NULL UNIQUE REFERENCES items, joined INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS separated(ebook TEXT, audio TEXT, PRIMARY KEY(ebook,audio)) STRICT;
CREATE TABLE IF NOT EXISTS preferences(
 user TEXT PRIMARY KEY REFERENCES users, mode TEXT NOT NULL DEFAULT 'system', theme TEXT NOT NULL DEFAULT '',
 follow TEXT NOT NULL DEFAULT 'ask', highlight INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE IF NOT EXISTS server_options(name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS managers(user TEXT PRIMARY KEY REFERENCES users) STRICT;
CREATE TABLE IF NOT EXISTS palettes(id TEXT PRIMARY KEY, name TEXT UNIQUE NOT NULL, light TEXT NOT NULL, dark TEXT NOT NULL, source TEXT NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS removed_marks(id TEXT PRIMARY KEY REFERENCES marks ON DELETE CASCADE, until INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS work(
 id TEXT PRIMARY KEY, owner TEXT NOT NULL REFERENCES users, item TEXT NOT NULL REFERENCES items,
 ebook TEXT REFERENCES items, kind TEXT NOT NULL, state TEXT NOT NULL, bitrate INTEGER NOT NULL,
 channels INTEGER NOT NULL, updated INTEGER NOT NULL, progress INTEGER NOT NULL DEFAULT 0,
 cursor INTEGER NOT NULL DEFAULT 0, note TEXT NOT NULL DEFAULT '', auto INTEGER NOT NULL DEFAULT 0,
 expires INTEGER, seconds REAL NOT NULL DEFAULT 0, processor TEXT NOT NULL DEFAULT '', claim TEXT NOT NULL DEFAULT ''
) STRICT;
-- v4 serialized every alignment against the audio ID. Only conversions
-- still compete for one active output of each format.
DROP INDEX IF EXISTS active_work;
CREATE UNIQUE INDEX IF NOT EXISTS active_conversion ON work(item,kind)
 WHERE kind IN ('m4b','mp3','opus') AND state IN ('queued','running','paused','requested','stopping');
CREATE UNIQUE INDEX IF NOT EXISTS active_alignment ON work(owner,item,ebook)
 WHERE kind='align' AND state IN ('queued','running','paused','requested','stopping');
-- A converted file can include artwork, tags and chapter names from its
-- original audience. Invalidate both running and completed copies on a move.
CREATE TABLE IF NOT EXISTS withdrawn_work(job TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE) STRICT;
CREATE TRIGGER IF NOT EXISTS withdraw_conversions AFTER UPDATE OF library,active,digest ON items
 WHEN NEW.library<>OLD.library OR (NEW.active=0 AND OLD.active<>0) OR NEW.digest<>OLD.digest BEGIN
 INSERT OR IGNORE INTO withdrawn_work SELECT id FROM work WHERE item=OLD.id AND kind IN ('m4b','mp3','opus');
 UPDATE work SET state='expired',claim='' WHERE item=OLD.id AND kind IN ('m4b','mp3','opus') AND state<>'removed';
END;
CREATE VIEW IF NOT EXISTS current_work AS
 SELECT w.*,w.rowid AS rowid FROM work w WHERE w.kind IN ('align','m4b','mp3','opus')
 AND NOT EXISTS(SELECT 1 FROM withdrawn_work x WHERE x.job=w.id);

-- Only kind='timing' rows own reusable checkpoints and timing data. They
-- never appear in Activity, job controls, clocks or map URLs.
CREATE TABLE IF NOT EXISTS timing_tasks(
 task TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE, cache TEXT NOT NULL,
 processor TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS timing_lookup ON timing_tasks(cache);
CREATE TABLE IF NOT EXISTS analysis_demand(
 job TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE, task TEXT NOT NULL REFERENCES timing_tasks,
 pair INTEGER NOT NULL, audio_digest TEXT NOT NULL, ebook_digest TEXT NOT NULL,
 approver TEXT REFERENCES users, legacy INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS timing_readers ON analysis_demand(task);
CREATE TABLE IF NOT EXISTS analysis_turns(
 user TEXT PRIMARY KEY REFERENCES users, scheduled INTEGER NOT NULL DEFAULT 0, enqueued INTEGER NOT NULL DEFAULT 0
) STRICT;
-- Pending requests for a shared pair are visible to readers who can approve
-- them. Private pairs never enter that queue, including after a promotion.
DROP VIEW IF EXISTS reader_analysis;
CREATE VIEW reader_analysis AS
 SELECT j.user,w.* FROM current_work w JOIN joined_books j ON j.ebook=w.ebook AND j.audio=w.item
 WHERE w.kind='align' AND NOT EXISTS(SELECT 1 FROM analysis_demand d WHERE d.job=w.id AND NOT d.legacy
   AND d.pair<>coalesce((SELECT rev FROM native_versions WHERE kind='pair' AND user=w.owner AND item=w.ebook),0))
 AND (w.owner=j.user OR
   (NOT EXISTS(SELECT 1 FROM private_libraries p JOIN items i ON i.library=p.library WHERE i.id IN(w.ebook,w.item))
    AND ((SELECT enabled FROM library_policy WHERE id=1)=0 OR
        (w.state='requested' AND EXISTS(SELECT 1 FROM effective_permissions p WHERE p.id=j.user AND p.analyze)))));
-- Readers have their own map handles, generations and pair clocks. Only
-- the immutable anchor sequence is shared. Older maps own their cues.
CREATE VIEW IF NOT EXISTS bound_cues AS
 SELECT m.job,c.ms,c.word,c.spine,c.para FROM native_maps m
 JOIN work w ON w.id=m.job AND w.kind='align'
 LEFT JOIN analysis_demand d ON d.job=m.job
 JOIN native_cues c ON c.job=coalesce(d.task,m.job);
-- Public v4 map handles must continue to work after activation. A legacy
-- handle grants no access to the corresponding job, or to an unpaired book.
DROP VIEW IF EXISTS reader_maps;
CREATE VIEW reader_maps AS
 SELECT j.user,w.id,w.item,w.ebook,w.updated,w.rowid AS rowid,
        m.ebook_generation,m.audio_generation,m.spine,m.pair
 FROM work w JOIN native_maps m ON m.job=w.id
 JOIN joined_books j ON j.ebook=w.ebook AND j.audio=w.item
 LEFT JOIN analysis_demand d ON d.job=w.id
 WHERE w.kind='align' AND w.state='ready' AND (j.user=w.owner OR d.job IS NULL OR d.legacy);
CREATE VIEW IF NOT EXISTS authorized_work AS
 SELECT w.id,w.owner,w.item,w.ebook,w.kind,d.task
 FROM current_work w JOIN effective_permissions p ON p.id=w.owner
 JOIN items a ON a.id=w.item AND a.active=1
 JOIN library_access g ON g.library=a.library AND g.user=w.owner
 LEFT JOIN items e ON e.id=w.ebook
 LEFT JOIN analysis_demand d ON d.job=w.id
 WHERE (w.kind<>'align' AND p.convert)
 OR (w.kind='align' AND EXISTS(SELECT 1 FROM joined_books j WHERE j.user=w.owner AND j.audio=w.item AND j.ebook=w.ebook)
   AND (d.job IS NULL OR (d.audio_digest=a.digest AND d.ebook_digest=e.digest AND d.pair=coalesce(
     (SELECT rev FROM native_versions WHERE kind='pair' AND user=w.owner AND item=w.ebook),0)))
   AND CASE WHEN w.auto THEN EXISTS(SELECT 1 FROM server_options WHERE name='auto' AND value='yes')
     ELSE p.analyze OR EXISTS(SELECT 1 FROM effective_permissions v JOIN joined_books j ON j.user=v.id
       WHERE v.id=d.approver AND v.analyze AND j.audio=w.item AND j.ebook=w.ebook) END);
CREATE TABLE IF NOT EXISTS cues(
 job TEXT REFERENCES work ON DELETE CASCADE, ms INTEGER, spine INTEGER NOT NULL, para INTEGER NOT NULL,
 PRIMARY KEY(job,ms)
) STRICT;
CREATE TABLE IF NOT EXISTS windows(job TEXT REFERENCES work ON DELETE CASCADE, seq INTEGER, ms INTEGER NOT NULL, voice INTEGER NOT NULL, first_word INTEGER, last_word INTEGER, PRIMARY KEY(job,seq)) STRICT;
-- Older interrupted jobs have word offsets in the original ASCII index.
CREATE TABLE IF NOT EXISTS word_indexes(job TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE, version INTEGER NOT NULL) STRICT;
-- Partial jobs without this row keep the original matcher. A veto survives a restart.
CREATE TABLE IF NOT EXISTS alignment_rules(
 job TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE, version INTEGER NOT NULL,
 credits_ms INTEGER, bonus_ms INTEGER, veto INTEGER NOT NULL DEFAULT 0
) STRICT;
-- Provisional offsets are never part of the live matcher's state or a published map.
CREATE TABLE IF NOT EXISTS reference_tails(
 job TEXT PRIMARY KEY REFERENCES work ON DELETE CASCADE, words INTEGER NOT NULL,
 veto INTEGER NOT NULL DEFAULT 0, merged INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE IF NOT EXISTS reference_windows(
 job TEXT REFERENCES reference_tails ON DELETE CASCADE, seq INTEGER, marks TEXT NOT NULL,
 PRIMARY KEY(job,seq)
) STRICT;
CREATE TRIGGER IF NOT EXISTS cancel_reference_tail AFTER UPDATE OF state ON work
 WHEN NEW.state='canceled' BEGIN
 DELETE FROM reference_tails WHERE job=NEW.id;
END;
-- What each spoken window sounds like anywhere in the book, kept until the
-- verdict. Only a failed alignment reads it.
CREATE TABLE IF NOT EXISTS heard_windows(
 job TEXT REFERENCES work ON DELETE CASCADE, seq INTEGER, marks TEXT NOT NULL,
 PRIMARY KEY(job,seq)
) STRICT;
CREATE TRIGGER IF NOT EXISTS cancel_heard_windows AFTER UPDATE OF state ON work
 WHEN NEW.state='canceled' BEGIN
 DELETE FROM heard_windows WHERE job=NEW.id;
END;
CREATE INDEX IF NOT EXISTS alignment_history ON work(item,ebook,updated) WHERE kind='align';
CREATE INDEX IF NOT EXISTS reverse_cues ON cues(job,spine,para,ms);
-- 'pairs' is the shared baseline. Preserve its three-column shape for old
-- backups. Only new automatic matches are reconsidered on metadata edits.
CREATE TABLE IF NOT EXISTS automatic_pairs(
 ebook TEXT PRIMARY KEY REFERENCES pairs(ebook) ON DELETE CASCADE
) STRICT;
CREATE TABLE IF NOT EXISTS user_pairs(
 user TEXT REFERENCES users ON DELETE CASCADE,
 ebook TEXT REFERENCES items, audio TEXT NOT NULL REFERENCES items,
 manual INTEGER NOT NULL CHECK(manual IN (0,1)),
 PRIMARY KEY(user,ebook), UNIQUE(user,audio)
) STRICT;
CREATE TABLE IF NOT EXISTS user_separated(
 user TEXT REFERENCES users ON DELETE CASCADE, ebook TEXT REFERENCES items, audio TEXT REFERENCES items,
 PRIMARY KEY(user,ebook,audio)
) STRICT;
CREATE INDEX IF NOT EXISTS private_text ON user_pairs(ebook);
CREATE INDEX IF NOT EXISTS private_audio ON user_pairs(audio);

-- EPUB files holding the same text, linked in both directions. Library tools
-- rewrite metadata inside a file, so copies of one book rarely share a digest.
CREATE TABLE IF NOT EXISTS same_text(
 item TEXT REFERENCES items ON DELETE CASCADE, twin TEXT REFERENCES items ON DELETE CASCADE,
 PRIMARY KEY(item,twin)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS same_text_twin ON same_text(twin);
-- The longest sections of each compared EPUB find candidates for the next.
CREATE TABLE IF NOT EXISTS text_compared(item TEXT PRIMARY KEY REFERENCES items ON DELETE CASCADE) STRICT;
CREATE TABLE IF NOT EXISTS text_keys(
 sha256 TEXT, item TEXT REFERENCES items ON DELETE CASCADE, PRIMARY KEY(sha256,item)
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS text_key_items ON text_keys(item);

DROP VIEW IF EXISTS book_genres;
DROP VIEW IF EXISTS reader_works;
DROP VIEW IF EXISTS joined_books;
DROP VIEW IF EXISTS visible_preferences;
-- An unavailable file or a lost grant suspends the preference. It cannot
-- displace a currently accessible pair, nor expose either hidden endpoint.
CREATE VIEW visible_preferences AS
 SELECT p.user,p.ebook,p.audio FROM user_pairs p
 JOIN items e ON e.id=p.ebook AND e.active=1 AND e.kind='epub'
 JOIN items a ON a.id=p.audio AND a.active=1 AND a.kind='audio'
 WHERE EXISTS(SELECT 1 FROM library_access g WHERE g.user=p.user AND g.library=e.library)
 AND EXISTS(SELECT 1 FROM library_access g WHERE g.user=p.user AND g.library=a.library);
CREATE VIEW joined_books AS
 SELECT user,ebook,audio FROM visible_preferences
 UNION ALL
 SELECT g.user,p.ebook,p.audio FROM pairs p
 JOIN items e ON e.id=p.ebook AND e.active=1 AND e.kind='epub'
 JOIN items a ON a.id=p.audio AND a.active=1 AND a.kind='audio'
 JOIN grants g ON g.library=e.library JOIN grants ga ON ga.user=g.user AND ga.library=a.library
 JOIN users u ON u.id=g.user AND u.active
 WHERE NOT EXISTS(SELECT 1 FROM visible_preferences v WHERE v.user=g.user AND v.ebook=p.ebook)
 AND NOT EXISTS(SELECT 1 FROM visible_preferences v WHERE v.user=g.user AND v.audio=p.audio)
 AND NOT EXISTS(SELECT 1 FROM user_separated s WHERE s.user=g.user AND s.ebook=p.ebook AND s.audio=p.audio);

CREATE TRIGGER IF NOT EXISTS shared_pair_only BEFORE INSERT ON pairs
 WHEN EXISTS(SELECT 1 FROM items i JOIN private_libraries p ON p.library=i.library WHERE i.id IN (NEW.ebook,NEW.audio))
 BEGIN SELECT RAISE(ABORT,'shared editions required'); END;
CREATE TRIGGER IF NOT EXISTS shared_pair_update BEFORE UPDATE OF ebook,audio ON pairs
 WHEN EXISTS(SELECT 1 FROM items i JOIN private_libraries p ON p.library=i.library WHERE i.id IN (NEW.ebook,NEW.audio))
 BEGIN SELECT RAISE(ABORT,'shared editions required'); END;
-- Copy an unchanged pair before a withdrawal. The reader never experiences
-- a split/rejoin (which would invalidate in-flight positions and undo).
CREATE TRIGGER IF NOT EXISTS preserve_pair_on_withdrawal BEFORE UPDATE OF library ON items
 WHEN NEW.library<>OLD.library AND EXISTS(SELECT 1 FROM private_libraries WHERE library=NEW.library)
 BEGIN
 INSERT OR IGNORE INTO user_pairs(user,ebook,audio,manual)
 SELECT j.user,j.ebook,j.audio,NOT EXISTS(SELECT 1 FROM automatic_pairs a WHERE a.ebook=j.ebook)
 FROM joined_books j JOIN private_libraries p ON p.owner=j.user
 WHERE p.library=NEW.library AND OLD.id IN (j.ebook,j.audio);
 DELETE FROM pairs WHERE ebook=OLD.id OR audio=OLD.id;
END;
-- Presentation groups never introduce a companion or authorize a write.
-- Build connected components from confirmed, scoped pairs, exact copies
-- across libraries and EPUBs with the same text. Filename and title have no
-- part in recording or text identity.
CREATE VIEW reader_works(user,item,work) AS
 WITH RECURSIVE visible AS MATERIALIZED (
   SELECT g.user,i.id,i.library,i.kind,
     CASE WHEN (SELECT enabled FROM library_policy)<>0 AND json_array_length(i.tracks)>0 THEN (
       SELECT json_group_array(json_array(digest,bytes))
       FROM (SELECT t.value->>'digest' AS digest,t.value->>'bytes' AS bytes
         FROM json_each(i.tracks) t ORDER BY t.key)
       HAVING count(*)=count(*) FILTER (WHERE length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'
         AND typeof(bytes)='integer' AND bytes>0)
     ) END AS recording
   FROM items i JOIN library_access g ON g.library=i.library
   WHERE i.active=1 AND i.kind IN ('epub','audio')
 ), selected AS MATERIALIZED (SELECT * FROM joined_books),
 links(user,src,dst) AS MATERIALIZED (
   SELECT user,ebook,audio FROM selected
   UNION ALL
   -- A displaced shared pair confirms an alternative, but only when both
   -- endpoints and a selected replacement are in this browsing scope.
   SELECT j.user,p.ebook,p.audio FROM user_pairs u
   CROSS JOIN pairs p ON (p.ebook=u.ebook AND p.audio<>u.audio) OR (p.audio=u.audio AND p.ebook<>u.ebook)
   CROSS JOIN selected j ON j.user=u.user AND j.ebook=u.ebook AND j.audio=u.audio
   CROSS JOIN visible e ON e.user=j.user AND e.id=p.ebook
   CROSS JOIN visible a ON a.user=j.user AND a.id=p.audio
   WHERE NOT EXISTS(SELECT 1 FROM user_separated s WHERE s.user=j.user AND s.ebook=p.ebook AND s.audio=p.audio)
   UNION ALL
   SELECT x.user,x.id,y.id FROM visible x JOIN visible y
     ON x.user=y.user AND x.kind=y.kind AND x.recording=y.recording
     AND x.library<>y.library AND x.id<y.id WHERE x.recording IS NOT NULL
   UNION ALL
   SELECT x.user,x.id,y.id FROM same_text s CROSS JOIN visible x ON x.id=s.item
     CROSS JOIN visible y ON y.user=x.user AND y.id=s.twin WHERE s.item<s.twin
 ), edges(user,src,dst) AS (
   SELECT * FROM links UNION ALL SELECT user,dst,src FROM links
 ), reachable(user,item,node) AS (
   SELECT user,id,id FROM visible
   UNION
   SELECT r.user,r.item,e.dst FROM reachable r JOIN edges e ON e.user=r.user AND e.src=r.node
 )
 SELECT r.user,r.item,coalesce(min(j.ebook),min(r.node)) FROM reachable r
 LEFT JOIN selected j ON j.user=r.user AND j.ebook=r.node
 GROUP BY r.user,r.item;

-- A genre on any accessible edition belongs to the whole work.
CREATE VIEW book_genres AS
 SELECT g.user,i.id AS item,g.work,
        trim(x.value,char(9,10,11,12,13,32,160,12288)) AS name
 FROM editions i JOIN reader_works g ON g.item=i.id
 JOIN json_each(i.data,'$.genres') x
 WHERE i.active=1 AND json_type(i.data,'$.genres') IN ('array','text')
 AND x.type='text' AND name<>'' AND instr(name,char(0))=0;
CREATE TABLE IF NOT EXISTS theme_preview(user TEXT PRIMARY KEY REFERENCES users, nonce TEXT NOT NULL, name TEXT NOT NULL, source TEXT NOT NULL, light TEXT NOT NULL, dark TEXT NOT NULL, expires INTEGER NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS ebook_preview(id TEXT PRIMARY KEY, user TEXT NOT NULL REFERENCES users, library TEXT NOT NULL REFERENCES libraries, source TEXT NOT NULL, title TEXT NOT NULL, author TEXT NOT NULL, root TEXT NOT NULL, tracks TEXT NOT NULL, expires INTEGER NOT NULL) STRICT;

-- Absent means both styles follow the same theme. Empty means server default.
CREATE TABLE IF NOT EXISTS dark_preferences(
 user TEXT PRIMARY KEY REFERENCES users, theme TEXT NOT NULL
) STRICT;
DELETE FROM server_options WHERE name='registration';
CREATE TABLE IF NOT EXISTS user_permissions(
 user TEXT PRIMARY KEY REFERENCES users ON DELETE CASCADE,
 invite INTEGER, upload INTEGER, analyze INTEGER, convert INTEGER, metadata INTEGER, install INTEGER
) STRICT;
-- Keep existing v4 permission rows and their native invalidation triggers intact.
CREATE TABLE IF NOT EXISTS library_permissions(
 user TEXT PRIMARY KEY REFERENCES user_permissions(user) ON DELETE CASCADE,
 private_upload INTEGER CHECK(private_upload IN (0,1)),
 manage_shared INTEGER CHECK(manage_shared IN (0,1))
) STRICT;
DROP VIEW IF EXISTS effective_permissions;
CREATE VIEW IF NOT EXISTS account_permissions AS
 WITH roles AS (
   SELECT id,active,download,role IN ('root','admin') AS administrator,
     role='user' AND EXISTS(SELECT 1 FROM managers WHERE user=users.id) AS manager
   FROM users
 ), enabled AS (SELECT name FROM server_options WHERE value='yes')
 SELECT id,active,administrator,
   administrator OR (manager AND coalesce(invite,'invite_manager' IN enabled)) AS invite,
   administrator OR coalesce(upload,(CASE WHEN manager THEN 'upload_manager' ELSE 'upload_reader' END) IN enabled) AS upload,
   administrator OR coalesce(analyze,manager) AS analyze,
   download AND (administrator OR coalesce(convert,manager)) AS convert,
   administrator OR coalesce(metadata,0) AS metadata,
   administrator OR coalesce(install,(CASE WHEN manager THEN 'allow_manager' ELSE 'allow_reader' END) IN enabled) AS install,
   administrator OR coalesce(private_upload,(CASE WHEN manager THEN 'private_manager' ELSE 'private_reader' END) IN enabled) AS private_upload,
   administrator OR coalesce(manage_shared,CASE WHEN manager THEN
      coalesce((SELECT value='yes' FROM server_options WHERE name='manage_manager'),1)
      ELSE 'manage_reader' IN enabled END) AS manage_shared
 FROM roles LEFT JOIN user_permissions p ON id=p.user LEFT JOIN library_permissions l USING(user);
CREATE VIEW effective_permissions AS
 SELECT id,invite,upload,analyze,convert,metadata,install,
   private_upload AND (SELECT enabled=1 FROM library_policy WHERE id=1) AS private_upload,
   manage_shared
 FROM account_permissions WHERE active;

-- Snapshot the upload entitlement once, including temporarily disabled accounts.
-- Later grants, pauses and restarts must never override an administrator's choice.
CREATE TRIGGER IF NOT EXISTS seed_private_uploads AFTER UPDATE OF enabled ON library_policy
 WHEN OLD.enabled=0 AND NEW.enabled=1 BEGIN
 INSERT OR IGNORE INTO user_permissions(user)
   SELECT id FROM account_permissions WHERE upload AND NOT administrator;
 INSERT INTO library_permissions(user,private_upload)
   SELECT id,1 FROM account_permissions WHERE upload AND NOT administrator
   ON CONFLICT(user) DO UPDATE SET private_upload=1 WHERE private_upload IS NULL;
END;

-- Browser logins are first-party. An embedded tool inherits its parent
-- device's negotiated scope, even if its temporary cookie looks identical.
CREATE TRIGGER IF NOT EXISTS browser_scope AFTER UPDATE OF access ON logins
 WHEN NEW.access LIKE 'web:%' AND NEW.id NOT LIKE 'tool-%'
 BEGIN INSERT OR IGNORE INTO private_sessions VALUES(NEW.id); END;
CREATE TRIGGER IF NOT EXISTS browser_scope_insert AFTER INSERT ON logins
 WHEN NEW.access LIKE 'web:%' AND NEW.id NOT LIKE 'tool-%'
 BEGIN INSERT OR IGNORE INTO private_sessions VALUES(NEW.id); END;
INSERT OR IGNORE INTO private_sessions SELECT id FROM logins WHERE access LIKE 'web:%' AND id NOT LIKE 'tool-%';
CREATE TRIGGER IF NOT EXISTS tool_scope AFTER UPDATE OF child ON native_tools
 WHEN NEW.child IS NOT NULL AND EXISTS(SELECT 1 FROM private_sessions WHERE login=NEW.parent)
 BEGIN INSERT OR IGNORE INTO private_sessions VALUES(NEW.child); END;
COMMIT;
