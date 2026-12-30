CREATE TABLE IF NOT EXISTS metadata(
 item TEXT PRIMARY KEY REFERENCES items, data TEXT NOT NULL CHECK(json_valid(data)),
 original TEXT NOT NULL, revision INTEGER NOT NULL, updated INTEGER NOT NULL, source TEXT NOT NULL,
 cover BLOB, original_cover BLOB
) STRICT;
CREATE TABLE IF NOT EXISTS profiles(
 library TEXT NOT NULL REFERENCES libraries, name TEXT NOT NULL, biography TEXT NOT NULL,
 photo BLOB, asin TEXT, PRIMARY KEY(library,name)
) STRICT;
CREATE TABLE IF NOT EXISTS shelves(
 id TEXT PRIMARY KEY,library TEXT NOT NULL REFERENCES libraries,name TEXT NOT NULL,
 description TEXT NOT NULL,added INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS shelf_books(
 shelf TEXT REFERENCES shelves, item TEXT REFERENCES items, rank INTEGER NOT NULL,
 PRIMARY KEY(shelf,item)
) STRICT;
CREATE VIEW IF NOT EXISTS editions AS
 SELECT i.id,i.library,i.kind,i.tracks,i.added,i.active,
 coalesce(nullif(json_extract(m.data,'$.title'),''),i.title) title,
 coalesce(json_extract(m.data,'$.author'),i.author) author, coalesce(m.data,'{}') data,
 coalesce(m.updated,i.added) updated,coalesce(m.revision,0) revision
 FROM items i LEFT JOIN metadata m ON m.item=i.id;
CREATE VIEW IF NOT EXISTS bylines AS
 SELECT b.library,b.id,b.added,b.updated, a.value name FROM editions b,
 json_each(coalesce(json_extract(b.data,'$.contributors'),json_array(b.author))) a WHERE b.active=1 AND a.value<>'';
CREATE TABLE IF NOT EXISTS reading_copies(
 item TEXT PRIMARY KEY REFERENCES items, root TEXT NOT NULL, library TEXT NOT NULL REFERENCES libraries, source TEXT NOT NULL,
 UNIQUE(library,source)
) STRICT;

CREATE TABLE IF NOT EXISTS portrait_edits(
 library TEXT NOT NULL REFERENCES libraries, name TEXT NOT NULL, photo BLOB,
 revision INTEGER NOT NULL, updated INTEGER NOT NULL, PRIMARY KEY(library,name)
) STRICT;

CREATE TABLE IF NOT EXISTS uploaded_books(
 item TEXT PRIMARY KEY REFERENCES items, root TEXT UNIQUE NOT NULL
) STRICT;
-- Failed file verification suspends just this edition until recovery.
CREATE TABLE IF NOT EXISTS managed_pending(item TEXT PRIMARY KEY REFERENCES items) STRICT;
CREATE TRIGGER IF NOT EXISTS uploads_before_activation BEFORE UPDATE OF enabled ON library_policy
 WHEN OLD.enabled=0 AND NEW.enabled=1 AND EXISTS (SELECT 1 FROM managed_pending)
 BEGIN SELECT RAISE(ABORT,'Finish upload verification first'); END;
CREATE TABLE IF NOT EXISTS edition_aliases(
 item TEXT REFERENCES items ON DELETE CASCADE, source TEXT NOT NULL, external TEXT NOT NULL,
 PRIMARY KEY(item,source,external)
) STRICT;

-- Track logical usage independently of any physical deduplication. Keep
-- unattributed legacy uploads available for management without claiming them.
CREATE TRIGGER IF NOT EXISTS remember_upload AFTER INSERT ON uploaded_books BEGIN
 INSERT OR IGNORE INTO managed_editions(item,bytes)
 SELECT id,coalesce((SELECT sum(json_extract(value,'$.bytes')) FROM json_each(tracks)),0)
 FROM items WHERE id=NEW.item;
END;
INSERT OR IGNORE INTO managed_editions(item,bytes)
 SELECT id,coalesce((SELECT sum(json_extract(value,'$.bytes')) FROM json_each(tracks)),0)
 FROM items JOIN uploaded_books ON id=item WHERE id NOT IN (SELECT item FROM managed_editions);
CREATE TRIGGER IF NOT EXISTS no_private_shelf BEFORE INSERT ON shelf_books
 WHEN EXISTS(SELECT 1 FROM items i JOIN private_libraries p USING(library) WHERE i.id=NEW.item)
 BEGIN SELECT RAISE(ABORT,'Shared shelves require a shared edition'); END;
CREATE TRIGGER IF NOT EXISTS no_private_shelf_update BEFORE UPDATE OF item ON shelf_books
 WHEN EXISTS(SELECT 1 FROM items i JOIN private_libraries p USING(library) WHERE i.id=NEW.item)
 BEGIN SELECT RAISE(ABORT,'Shared shelves require a shared edition'); END;
