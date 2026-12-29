-- Additive web state. A v4 service can still start without the browser.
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
CREATE UNIQUE INDEX IF NOT EXISTS active_work ON work(item,kind) WHERE state IN ('queued','running','paused','requested','stopping');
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
CREATE INDEX IF NOT EXISTS alignment_history ON work(item,ebook,updated) WHERE kind='align';
CREATE INDEX IF NOT EXISTS reverse_cues ON cues(job,spine,para,ms);
CREATE VIEW IF NOT EXISTS joined_books AS
 SELECT g.user,p.ebook,p.audio FROM pairs p JOIN items e ON e.id=p.ebook AND e.active=1 AND e.kind='epub'
 JOIN items a ON a.id=p.audio AND a.active=1 AND a.kind='audio'
 JOIN grants g ON g.library=e.library JOIN grants ga ON ga.user=g.user AND ga.library=a.library;
-- A genre on either accessible edition belongs to the whole book. Use the
-- same work key for the stack, the filtered shelf and book details.
CREATE VIEW IF NOT EXISTS book_genres AS
 SELECT g.user,i.id AS item,coalesce(j.ebook,i.id) AS work,
        trim(x.value,char(9,10,11,12,13,32,160,12288)) AS name
 FROM editions i JOIN grants g ON g.library=i.library
 LEFT JOIN joined_books j ON j.user=g.user AND j.audio=i.id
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
CREATE VIEW IF NOT EXISTS effective_permissions AS
 WITH roles AS (
   SELECT id,download,role IN ('root','admin') AS administrator,
     role='user' AND EXISTS(SELECT 1 FROM managers WHERE user=users.id) AS manager
   FROM users WHERE active
 ), enabled AS (SELECT name FROM server_options WHERE value='yes')
 SELECT id,
   administrator OR (manager AND coalesce(invite,'invite_manager' IN enabled)) AS invite,
   administrator OR coalesce(upload,(CASE WHEN manager THEN 'upload_manager' ELSE 'upload_reader' END) IN enabled) AS upload,
   administrator OR coalesce(analyze,manager) AS analyze,
   download AND (administrator OR coalesce(convert,manager)) AS convert,
   administrator OR coalesce(metadata,0) AS metadata,
   administrator OR coalesce(install,(CASE WHEN manager THEN 'allow_manager' ELSE 'allow_reader' END) IN enabled) AS install
 FROM roles LEFT JOIN user_permissions ON id=user;
COMMIT;
