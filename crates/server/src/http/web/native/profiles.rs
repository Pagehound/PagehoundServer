//! Readium excludes non-linear EPUB entries. The browser and existing
//! bookmarks continue to address the raw spine, including auxiliary pages.
use super::*;
use anyhow::{Result, ensure};
use pagehound_trial::text::words_for_index;

fn profile(package: &mut media::Package) -> Result<String> {
    let mut spine = vec![];
    let mut count = 0;
    let mut bytes = 0;
    for raw in package.linear.clone() {
        let rows = package.paragraphs(raw)?;
        bytes += rows.iter().map(String::len).sum::<usize>();
        ensure!(bytes <= 32 * 1024 * 1024, "text too large");
        let words = words_for_index(&rows.join(" "), true);
        count += words.len();
        ensure!(count < 800000, "word index too large");
        spine.push(json!({"words":words.len(),"sha256":digest(&words.join(" "))}));
    }
    ensure!(count > 0, "empty profile");
    Ok(json!({"version":1,"spine":spine}).to_string())
}

// Background indexing reads every active edition, with the same media root
// that readers get. It never depends on one account's grants.
pub(in crate::http::web) const EDITIONS: &str = "SELECT i.id,i.library,i.title,i.author,i.kind,i.tracks,i.added,
        coalesce((SELECT root FROM reading_copies WHERE item=i.id),(SELECT root FROM uploaded_books WHERE item=i.id),
            (SELECT root FROM pinned_media WHERE item=i.id),l.root),'{}'
        FROM items i JOIN libraries l ON i.library=l.id WHERE i.active=1";

pub(crate) fn index_next(c: &Connection) -> Result<bool> {
    let b = c
        .query_row(
            &format!(
                "{EDITIONS} AND i.kind='epub'
                AND (NOT EXISTS(SELECT 1 FROM native_text WHERE item=i.id)
                OR EXISTS(SELECT 1 FROM native_profile_retry WHERE item=i.id)) LIMIT 1"
            ),
            [],
            Book::from_row,
        )
        .optional()?;
    let Some(b) = b else { return Ok(false) };
    let (order, data, description) = match media::Package::open(&b) {
        Ok(mut package) => (
            serde_json::to_string(&package.linear)?,
            profile(&mut package).ok(),
            package.description,
        ),
        Err(_) => ("[]".into(), None, String::new()),
    };
    // A replacement receives a new item ID. Managed copies have namespaced
    // scanner digests, so always derive the wire generation from tracks.
    let tx = rusqlite::Transaction::new_unchecked(c, rusqlite::TransactionBehavior::Immediate)?;
    // A scan can mark this item unavailable while we read the EPUB. Keep the
    // retry until the same item is back online.
    if !tx
        .prepare("SELECT 1 FROM items WHERE id=? AND active=1")?
        .exists([&b.id])?
    {
        return Ok(true);
    }
    // A failed retry keeps the previous reading order and description. A
    // successful retry uses the normal profile update trigger for device sync.
    tx.execute(
        "INSERT INTO native_text(item,generation,reading_order,profile,description) VALUES(?,?,?,?,?)
         ON CONFLICT(item) DO UPDATE SET reading_order=excluded.reading_order,
            profile=excluded.profile,description=excluded.description
         WHERE native_text.profile IS NULL AND excluded.profile IS NOT NULL
            AND native_text.generation=excluded.generation",
        params![b.id, recording(&b.tracks), order, data, description],
    )?;
    tx.execute("DELETE FROM native_profile_retry WHERE item=?", [&b.id])?;
    tx.commit()?;
    Ok(true)
}
pub(super) fn order(c: &Connection, b: &Book) -> Api<Vec<usize>> {
    let cached = c
        .query_row(
            "SELECT reading_order FROM native_text WHERE item=? AND generation=?",
            params![b.id, recording(&b.tracks)],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if let Some(linear) = cached {
        let order: Vec<usize> = serde_json::from_str(&linear).map_err(|_| CONFLICT)?;
        if !order.is_empty() {
            return Ok(order);
        }
    }
    Ok(media::Package::open(b)
        .map(|p| p.linear)
        .unwrap_or_default())
}
pub(super) fn raw(c: &Connection, b: &Book, spine: i64) -> Api<i64> {
    if b.kind == "audio" {
        return Ok(0);
    }
    order(c, b)?
        .get(spine as usize)
        .map(|&i| i as i64)
        .ok_or(CONFLICT)
}
