//! Keep the normal pass authoritative. Only a failed alignment may use
//! additional strict clusters that were outside the full-book position band.
use super::*;
use adaptation::{Marks, Window};
use pagehound_trial::Word;
use rusqlite::Transaction;

#[cfg(test)]
mod tests;

pub(super) fn pin(j: &Job, proposed: Option<usize>, compatible: bool) -> Result<Option<usize>> {
    let Some(prefix) = proposed.filter(|_| compatible) else {
        return Ok(None);
    };
    if j.cursor == 0 {
        j.c.execute(
            "INSERT OR IGNORE INTO reference_tails(job,words)
            SELECT job,?2 FROM alignment_rules WHERE job=?1 AND version=1 AND bonus_ms IS NULL",
            params![j.key, prefix as i64],
        )?;
    }
    // No row on an old interrupted job means no fallback. Never combine a
    // changed index with observations from a previous attempt.
    Ok(j.c
        .prepare("SELECT 1 FROM reference_tails WHERE job=? AND words=?")?
        .exists(params![j.key, prefix as i64])?
        .then_some(prefix))
}

#[derive(Default)]
pub(super) struct Evidence {
    marks: Marks,
    veto: bool,
    heard: Marks,
}
impl Evidence {
    // Keep the best supported passage anywhere in the book, whatever the
    // current position. Two recognizers can hear the same window.
    pub fn hear(&mut self, hits: &[(usize, usize)], spoken: &[Word]) {
        let marks = matching::strict(hits, spoken, 0);
        if marks.len() > self.heard.len() {
            self.heard = marks;
        }
    }

    // Observe both recognizers before their ordinary position filter. One
    // phrase in the credits can also appear on a copyright page.
    pub fn observe(
        &mut self,
        prefix: usize,
        fraction: f64,
        hits: &[(usize, usize)],
        spoken: &[Word],
        strict: Marks,
        missed: bool,
    ) {
        if hits.iter().any(|&(_, p)| p + 5 > prefix) {
            self.veto |= strict.last().is_some_and(|&(p, _)| p >= prefix)
                || !matching::strict(hits, spoken, prefix).is_empty()
                || hits.iter().any(|&(i, p)| {
                    p >= prefix
                        && hits
                            .iter()
                            .any(|&(k, q)| k >= i + 5 && q >= p + 5 && q - p < 180)
                });
        }
        let expected = fraction * prefix as f64;
        if missed
            && self.marks.is_empty()
            && !strict.is_empty()
            && strict
                .iter()
                .all(|&(p, _)| p < prefix && (p as f64 - expected).abs() <= prefix as f64 * 0.18)
        {
            self.marks = strict;
        }
    }

    pub fn record(self, tx: &Transaction<'_>, key: &str, w: &Window) -> Result<()> {
        if self.veto {
            tx.execute("UPDATE reference_tails SET veto=1 WHERE job=?", [key])?;
        }
        if w.voice {
            // A confirmed omission has no strict passage of its own.
            let marks = if self.heard.is_empty() {
                &w.marks
            } else {
                &self.heard
            };
            tx.execute(
                "INSERT INTO heard_windows VALUES(?,?,?)",
                params![key, w.seq, serde_json::to_string(marks)?],
            )?;
        }
        // A successful second recognizer, or a confirmed omission, wins.
        if w.marks.is_empty() && !self.marks.is_empty() {
            tx.execute(
                "INSERT INTO reference_windows VALUES(?,?,?)",
                params![key, w.seq, serde_json::to_string(&self.marks)?],
            )?;
        }
        Ok(())
    }
}

pub(super) struct Output<'a> {
    pub loc: &'a [(usize, usize)],
    pub mobile: &'a MobileIndex,
    pub linear: &'a [usize],
    pub duration: f64,
    pub compatible: bool,
}

impl Output<'_> {
    pub fn write(
        &self,
        tx: &Connection,
        key: &str,
        n: usize,
        stamp: i64,
        latest: &mut i64,
    ) -> Result<()> {
        let (part, para) = self.loc[n];
        tx.prepare_cached("INSERT OR IGNORE INTO cues VALUES(?,?,?,?)")?
            .execute(params![key, stamp, part as i64, para as i64])?;
        if self.compatible
            && stamp > *latest
            && stamp < (self.duration * 1000.) as i64
            && let Some(word) = self.mobile.offsets[n]
            && let Ok(chapter) = self.linear.binary_search(&part)
        {
            tx.prepare_cached("INSERT INTO native_cues VALUES(?,?,?,?,?)")?
                .execute(params![
                    key,
                    stamp,
                    word as i64,
                    chapter as i64,
                    para as i64
                ])?;
            *latest = stamp;
        }
        Ok(())
    }

    fn enough_native(&self, c: &Connection, key: &str) -> Result<bool> {
        let count: i64 =
            c.query_row("SELECT count(*) FROM native_cues WHERE job=?", [key], |r| {
                r.get(0)
            })?;
        Ok(count * 10 >= self.loc.len() as i64 * 4)
    }

    pub fn finish(&self, j: &Job, prefix: Option<usize>) -> Result<&'static str> {
        let mut tx = Transaction::new_unchecked(j.c, TransactionBehavior::Immediate)?;
        j.check()?;
        let key = &j.key;
        let merged = tx
            .prepare("SELECT 1 FROM reference_tails WHERE job=? AND merged")?
            .exists([key])?;
        // A crash after commit but before 'ready' must recheck the stricter
        // verdict, never pass the combined marks off as baseline observations.
        let mut status = if merged {
            "mismatch"
        } else {
            quality(&tx, key, self.duration, self.loc.len())?
        };
        if status != "ready"
            && let Some(body) = prefix
            && self.compatible
            && tx
                .prepare("SELECT 1 FROM reference_tails WHERE job=? AND words=? AND veto=0")?
                .exists(params![key, body as i64])?
        {
            let mut trial = tx.savepoint()?;
            if (merged || self.fill(&trial, key, body)?) && self.proven(&trial, key, body)? {
                trial.execute("UPDATE reference_tails SET merged=1 WHERE job=?", [key])?;
                trial.commit()?;
                status = "ready";
            } else {
                trial.rollback()?;
            }
        }
        if status != "ready" && self.compatible {
            let mut trial = tx.savepoint()?;
            if self.retrace(&trial, key)?
                && self.enough_native(&trial, key)?
                && quality(&trial, key, self.duration, self.loc.len())? == "ready"
            {
                trial.commit()?;
                status = "ready";
            } else {
                trial.rollback()?;
            }
        }
        tx.execute("DELETE FROM reference_windows WHERE job=?", [key])?;
        tx.execute("DELETE FROM heard_windows WHERE job=?", [key])?;
        if status != "ready" || !self.enough_native(&tx, key)? {
            tx.execute("DELETE FROM native_maps WHERE job=?", [key])?;
        }
        tx.commit()?;
        Ok(status)
    }

    fn proven(&self, c: &Connection, key: &str, body: usize) -> Result<bool> {
        let (voice, matched, start, end, first, last) = c.query_row(
            "SELECT count(*),count(first_word),coalesce(min(first_word),0),coalesce(max(last_word),0),
               coalesce((SELECT min(ms) FROM cues WHERE job=?1),0),coalesce((SELECT max(ms) FROM cues WHERE job=?1),0)
             FROM windows WHERE job=?1 AND voice",
            [key],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, u32>(2)? as usize,
                    r.get::<_, u32>(3)? as usize,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )?;
        // Require support in the opening 5%, and through 99.5% of the
        // text within the last 2% of playback. Keep all voiced windows.
        Ok(start * 20 <= body
            && first as f64 <= self.duration * 50.
            && end < body
            && (end + 1) * 200 >= body * 199
            && last as f64 >= self.duration * 980.
            && self.enough_native(c, key)?
            && distributed(c, key, self.duration, self.loc.len(), body, voice, matched)? == "ready")
    }

    fn fill(&self, c: &Connection, key: &str, body: usize) -> Result<bool> {
        // Snapshot neighboring baseline words before updating any windows.
        let windows = c
            .prepare(
                "SELECT seq,ms,first_word,last_word,
                lead(ms) OVER (ORDER BY seq),
                min(first_word) OVER (ORDER BY seq ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING)
            FROM windows WHERE job=? ORDER BY seq",
            )?
            .query_map([key], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<u32>>(2)?.map(|v| v as usize),
                    r.get::<_, Option<u32>>(3)?.map(|v| v as usize),
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<u32>>(5)?.map(|v| v as usize),
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut staged = c.prepare("SELECT marks FROM reference_windows WHERE job=? AND seq=?")?;
        let mut filled = false;
        let (mut prior, mut at, mut anchors) = (0, 0, 0);
        for (seq, ms, first, last, next_ms, next_word) in windows {
            if let (Some(_), Some(word)) = (first, last) {
                if word >= body {
                    return Ok(false);
                }
                prior = word;
                at = ms;
                anchors += 1;
                continue;
            }
            if anchors < 3 {
                continue;
            }
            let Some(raw) = staged
                .query_row(params![key, seq], |r| r.get::<_, String>(0))
                .optional()?
            else {
                continue;
            };
            let points: Marks = serde_json::from_str(&raw)?;
            let until = next_ms
                .unwrap_or((self.duration * 1000.) as i64)
                .min(ms + 26000);
            // The usual 180-word neighborhood, plus up to 6.5 words
            // per second since the last reliable window. Cap recovery at 2,000 words.
            let limit = (180 + ((ms - at).max(0) as usize * 65 / 10000)).min(2000);
            if points.is_empty()
                || points[0].0 > prior + limit
                || points.iter().any(|&(word, t)| {
                    word <= prior
                        || word >= body.min(next_word.unwrap_or(body))
                        || ms + i64::from(t) >= until
                })
                || points
                    .windows(2)
                    .any(|p| p[0].0 >= p[1].0 || p[0].1 > p[1].1)
                || c.prepare_cached("SELECT 1 FROM cues WHERE job=? AND ms>=? AND ms<? LIMIT 1")?
                    .exists(params![key, ms, until])?
            {
                continue;
            }
            // Mobile offsets increase with raw words but omit non-linear
            // files. Interior fills need local bounds, not the map's last cue.
            let (lo, hi) = c.query_row(
                "SELECT
                (SELECT word FROM native_cues WHERE job=?1 AND ms<?2 ORDER BY ms DESC LIMIT 1),
                (SELECT word FROM native_cues WHERE job=?1 AND ms>=?2 ORDER BY ms LIMIT 1)",
                params![key, ms],
                |r| {
                    Ok((
                        r.get::<_, Option<u32>>(0)?.map(|v| v as usize),
                        r.get::<_, Option<u32>>(1)?.map(|v| v as usize),
                    ))
                },
            )?;
            if points
                .iter()
                .filter_map(|&(w, _)| self.mobile.offsets[w])
                .any(|w| lo.is_some_and(|p| w <= p) || hi.is_some_and(|p| w >= p))
            {
                continue;
            }
            let mut latest = ms - 1;
            for &(word, t) in &points {
                self.write(c, key, word, ms + i64::from(t), &mut latest)?;
            }
            prior = points.last().unwrap().0;
            at = ms;
            c.execute(
                "UPDATE windows SET first_word=?,last_word=? WHERE job=? AND seq=?",
                params![points[0].0 as i64, prior as i64, key, seq],
            )?;
            filled = true;
        }
        Ok(filled)
    }
}
