use super::*;

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Map {
    version: u8,
    id: String,
    ebook: String,
    audio: String,
    ebook_generation: String,
    audio_generation: String,
    tracks: Vec<Value>,
    spine: Vec<Value>,
    anchors: Vec<[i64; 4]>,
    gaps: Vec<[i64; 2]>,
}

const MAX_MAP: usize = 32 * 1024 * 1024;

fn connected(prev: [i64; 4], next: [i64; 4]) -> bool {
    next[0] - prev[0] <= 5000 && next[1] - prev[1] <= 12
}

// Use exactly the same anchors as a downloaded map. The last anchor before
// an omission covers its own millisecond only, even within one paragraph.
pub(in crate::http::web) fn web_ranges(c: &Connection, e: &Book, id: &str) -> Api<Vec<[i64; 4]>> {
    let order = profiles::order(c, e)?;
    let mut q = c.prepare("SELECT ms,word,spine,para FROM bound_cues WHERE job=? ORDER BY ms")?;
    let mut ranges: Vec<[i64; 4]> = Vec::new();
    let mut prev = [0; 4];
    for row in q.query_map([id], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))? {
        let cue = row?;
        let [ms, _, part, para] = cue;
        let raw = *order.get(part as usize).ok_or(CONFLICT)? as i64;
        if let Some(last) = ranges.last_mut()
            && connected(prev, cue)
        {
            if last[2] == raw && last[3] == para {
                last[1] = ms;
                prev = cue;
                continue;
            }
            last[1] = ms - 1;
        }
        ranges.push([ms, ms, raw, para]);
        prev = cue;
    }
    Ok(ranges)
}
pub(super) async fn get_map(
    State(s): State<App>,
    h: HeaderMap,
    Path(key): Path<String>,
) -> Api<Response> {
    let _gate = s
        .inspections
        .clone()
        .try_acquire_owned()
        .map_err(|_| BUSY)?;
    let bytes = s.request(&h, false, move |c, u| export(c, u, key)).await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], bytes).into_response())
}

fn export(c: &Connection, u: &User, key: String) -> Api<Vec<u8>> {
    if !u.download {
        return Err(FORBIDDEN);
    }
    let (ebook, audio, data) = c
        .query_row(
            "SELECT m.ebook,m.item,m.spine FROM reader_maps m
        JOIN joined_books j ON j.user=m.user AND j.ebook=m.ebook AND j.audio=m.item
        WHERE m.id=? AND m.user=?",
            params![key, u.id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
        .ok_or(MISSING)?;
    let e = book(c, &u.id, &ebook)?;
    let a = book(c, &u.id, &audio)?;
    if jobs::map_id(c, u, &e, &a)?.as_deref() != Some(&key) {
        return Err(CONFLICT);
    }
    let spine: Vec<Value> = serde_json::from_str(&data).map_err(|_| CONFLICT)?;
    if profiles::order(c, &e)?.len() != spine.len() {
        return Err(CONFLICT);
    }
    let mut total = 0;
    let mut sections = vec![];
    for part in &spine {
        let n = part["words"]
            .as_i64()
            .filter(|n| (0..=800000).contains(n))
            .ok_or(CONFLICT)?;
        sections.push(total..total + n);
        total += n;
    }
    let mut offset = 0.;
    let tracks = a
        .tracks
        .iter()
        .map(|t| {
            let x = json!({"bytes":t.bytes,"sha256":t.digest,"seconds":t.secs,"offset":offset});
            offset += t.secs;
            x
        })
        .collect();
    let duration = (offset * 1000.) as i64;
    let mut anchors = vec![];
    let mut gaps = vec![];
    let mut q = c.prepare(
        "SELECT ms,word,spine,para FROM bound_cues WHERE job=? ORDER BY ms LIMIT 800001",
    )?;
    let mut prev = [-1, -1, 0, 0];
    for row in q.query_map([&key], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))? {
        let cue: [i64; 4] = row?;
        let [ms, word, part, para] = cue;
        if ms <= prev[0]
            || word <= prev[1]
            || ms >= duration
            || para < 0
            || part < 0
            || !sections
                .get(part as usize)
                .is_some_and(|r| r.contains(&word))
            || anchors.len() >= 800000
        {
            return Err(CONFLICT);
        }
        if prev[0] < 0 {
            if ms > 0 {
                gaps.push([0, ms]);
            }
        } else if !connected(prev, cue) && ms > prev[0] + 1 {
            gaps.push([prev[0] + 1, ms]);
        }
        anchors.push(cue);
        prev = cue;
    }
    if anchors.is_empty() {
        return Err(CONFLICT);
    }
    if prev[0] + 1 < duration {
        gaps.push([prev[0] + 1, duration]);
    }
    let result = Map {
        version: 1,
        id: key,
        ebook,
        audio,
        ebook_generation: recording(&e.tracks),
        audio_generation: recording(&a.tracks),
        tracks,
        spine,
        anchors,
        gaps,
    };
    let data = serde_json::to_vec(&result).map_err(|_| CONFLICT)?;
    if data.len() > MAX_MAP {
        return Err(Error(Code::PAYLOAD_TOO_LARGE));
    }
    Ok(data)
}

#[test]
fn reused_map_exports_only_the_current_readers_handle_and_editions() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    c.execute_batch(include_str!("../../../schema.sql"))
        .unwrap();
    c.execute_batch(include_str!("../../catalog.sql")).unwrap();
    c.execute_batch(include_str!("../schema.sql")).unwrap();
    c.execute_batch(include_str!("schema.sql")).unwrap();
    c.execute_batch("INSERT INTO native_identity VALUES(1,'test',1,1);
        UPDATE library_policy SET enabled=1;
        INSERT INTO users VALUES('alice','alice','unused',1,1,'user'),('bob','bob','unused',1,1,'admin');
        INSERT INTO libraries VALUES('home','Household','/unused');
        INSERT INTO grants SELECT id,'home' FROM users;
        INSERT INTO items VALUES ('e','home','text',1,1,'Example','Author','epub','[]');").unwrap();
    let tracks=json!([{"rel":"a","mime":"audio/mpeg","bytes":100,"secs":12.0,"title":"sample",
        "number":null,"total":null,"disc":0,"discs":null,"digest":digest("test-audio"),"stamp":"sample",
        "album":"","author":""}]).to_string();
    c.execute(
        "INSERT INTO items VALUES('a','home','sound',1,1,'Example','Author','audio',?)",
        [tracks],
    )
    .unwrap();
    c.execute_batch(
        "INSERT INTO pairs VALUES('e','a',1);
        INSERT INTO work(id,owner,item,ebook,kind,state,bitrate,channels,updated) VALUES
            ('internal-task','alice','a','e','timing','ready',0,0,1),
            ('first-handle','alice','a','e','align','ready',0,0,2),
            ('second-handle','bob','a','e','align','ready',0,0,3);
        INSERT INTO timing_tasks VALUES('internal-task','internal-cache','auto');
        INSERT INTO analysis_demand SELECT id,'internal-task',1,'sound','text',NULL,0
            FROM work WHERE kind='align';",
    )
    .unwrap();
    let e = book(&c, "alice", "e").unwrap();
    let a = book(&c, "alice", "a").unwrap();
    c.execute(
        "INSERT INTO native_text VALUES('e',?,'[0]',NULL,'')",
        [recording(&e.tracks)],
    )
    .unwrap();
    c.execute(
        "INSERT INTO native_maps SELECT id,?,?,?,1 FROM work",
        params![
            recording(&e.tracks),
            recording(&a.tracks),
            json!([{"words":100}]).to_string()
        ],
    )
    .unwrap();
    c.execute(
        "INSERT INTO native_cues VALUES('internal-task',10,1,0,1)",
        [],
    )
    .unwrap();
    let bob = User {
        id: "bob".into(),
        name: "bob".into(),
        role: "admin".into(),
        login: "test".into(),
        download: true,
    };
    let bytes = export(&c, &bob, "second-handle".into()).unwrap();
    let data: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(data["id"], "second-handle");
    assert_eq!(data["anchors"], json!([[10, 1, 0, 1]]));
    assert!(!data.to_string().contains("internal"));
    for hidden in ["first-handle", "internal-task", "internal-cache"] {
        assert_eq!(
            export(&c, &bob, hidden.into()).unwrap_err().0,
            Code::NOT_FOUND
        );
    }
    c.execute("DELETE FROM grants WHERE user='bob'", [])
        .unwrap();
    assert_eq!(
        export(&c, &bob, "second-handle".into()).unwrap_err().0,
        Code::NOT_FOUND
    );
}
