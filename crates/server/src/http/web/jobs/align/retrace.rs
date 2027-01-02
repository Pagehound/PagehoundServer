//! The normal pass only moves forward. A footnote read aloud can carry it to
//! the notes at the back, and a long unread index can push the right passage
//! outside the position band. Before failing, lay the whole recording out again.
use super::*;
use adaptation::Marks;
use reference::Output;

#[cfg(test)]
mod tests;

// The passages in reading order that cover the most words. A passage read out
// of order never joins, so it cannot hide the chapters that follow it.
fn path(heard: &[(i64, i64, Marks)]) -> Vec<usize> {
    let mut best: Vec<(usize, Option<usize>)> = Vec::with_capacity(heard.len());
    for (i, (_, _, marks)) in heard.iter().enumerate() {
        let start = marks[0].0;
        let before = (0..i)
            .filter(|&k| heard[k].2.last().is_some_and(|v| v.0 < start))
            .max_by_key(|&k| best[k].0);
        best.push((marks.len() + before.map_or(0, |k| best[k].0), before));
    }
    let mut at = (0..best.len()).max_by_key(|&i| best[i].0);
    let mut path = vec![];
    while let Some(i) = at {
        path.push(i);
        at = best[i].1;
    }
    path.reverse();
    path
}

impl Output<'_> {
    // Replaces this job's matches. The caller keeps the result only if it
    // passes the same checks as any other book.
    pub(super) fn retrace(&self, c: &Connection, key: &str) -> Result<bool> {
        // An older worker saved part of this job without these passages.
        if c.prepare(
            "SELECT 1 FROM windows w WHERE job=? AND voice
             AND NOT EXISTS(SELECT 1 FROM heard_windows WHERE job=w.job AND seq=w.seq)",
        )?
        .exists([key])?
        {
            return Ok(false);
        }
        let mut heard = vec![];
        let mut q = c.prepare(
            "SELECT w.seq,w.ms,h.marks FROM windows w JOIN heard_windows h USING(job,seq)
             WHERE job=? ORDER BY w.seq",
        )?;
        let mut rows = q.query([key])?;
        while let Some(r) = rows.next()? {
            let marks: Marks = serde_json::from_str(&r.get::<_, String>(2)?)?;
            if !marks.is_empty() {
                heard.push((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, marks));
            }
        }
        for sql in [
            "DELETE FROM cues WHERE job=?",
            "DELETE FROM native_cues WHERE job=?",
            "UPDATE windows SET first_word=NULL,last_word=NULL WHERE job=?",
        ] {
            c.execute(sql, [key])?;
        }
        let mut latest = -1;
        for i in path(&heard) {
            let (seq, ms, marks) = &heard[i];
            for &(word, at) in marks {
                self.write(c, key, word, ms + i64::from(at), &mut latest)?;
            }
            c.execute(
                "UPDATE windows SET first_word=?,last_word=? WHERE job=? AND seq=?",
                params![
                    marks[0].0 as i64,
                    marks.last().map(|v| v.0 as i64),
                    key,
                    seq
                ],
            )?;
        }
        Ok(true)
    }
}
