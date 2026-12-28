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
CREATE TABLE IF NOT EXISTS edition_aliases(
 item TEXT REFERENCES items ON DELETE CASCADE, source TEXT NOT NULL, external TEXT NOT NULL,
 PRIMARY KEY(item,source,external)
) STRICT;
