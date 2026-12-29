//! A dramatization can skip a block of prose in the middle of an otherwise
//! well supported passage. Keep only the words we actually heard.
use super::*;
use pagehound_trial::Word;

#[cfg(test)]
mod tests;

pub(super) type Marks = Vec<(usize, u32)>;

// The common case still uses the original strict matcher. This second chance
// requires one cut, no conflicting phrase anywhere in the book, and a strict
// window on each side. Only the next window can confirm the right side.
pub(super) fn omission(
    hits: &[(usize, usize)],
    speech: &[Word],
    after: usize,
    words: usize,
    expected: f64,
    tolerance: f64,
) -> Option<Marks> {
    let mut points: Marks = Vec::new();
    let mut next = 0;
    let mut cut = None;
    for &(i, pos) in hits {
        // Overlapping 5-grams must agree on the location of every shared token.
        if i < next && points.last()?.0 + 1 != pos + (next - i) {
            return None;
        }
        for k in 0..5 {
            if i + k < next {
                continue;
            }
            let at = speech[i + k].ms;
            if at >= 26_000 {
                return None;
            }
            if let Some(&(word, ms)) = points.last() {
                let step = (pos + k).checked_sub(word)?;
                if step == 0 || at < ms {
                    return None;
                }
                if step > 24 {
                    if cut.is_some() || step > 120.min(words / 10) || at - ms > 8000 {
                        return None;
                    }
                    cut = Some(points.len());
                }
            }
            points.push((pos + k, at));
            next = i + k + 1;
        }
    }
    let first = points.first()?.0;
    let last = points.last()?.0;
    if first < after
        || first - after > 180
        || last - first > 260
        || (first as f64 - expected).abs() > tolerance
        || (last as f64 - expected).abs() > tolerance
        || points.len() * 100 < speech.len() * 45
    {
        return None;
    }
    let (left, right) = points.split_at(cut?);
    // Six distinct words require at least two unique phrases on that flank.
    // The omitted words never enter the speech-rate calculation.
    for side in [left, right] {
        let (w0, t0) = side[0];
        let &(w1, t1) = side.last()?;
        if side.len() < 6 || (w1 - w0) * 1000 > 8 * (t1 - t0) as usize {
            return None;
        }
    }
    Some(points)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bonus {
    credits: i64,
    start: i64,
}

impl Bonus {
    fn detect(chapters: &[(f64, String)], duration: f64) -> Option<Self> {
        let label = |s: &str| s.trim().to_ascii_lowercase();
        let (end, title) = chapters.last()?;
        if !matches!(
            label(title).as_str(),
            "bonus chapters closing credits" | "bonus chapter closing credits"
        ) || *end >= duration
        {
            return None;
        }
        for pair in chapters.windows(2).rev() {
            let (credits, name) = &pair[0];
            let (start, first) = &pair[1];
            if !matches!(
                label(first).as_str(),
                "bonus chapters opening credits"
                    | "bonus chapter opening credits"
                    | "bonus chapters"
                    | "bonus chapter"
            ) {
                continue;
            }
            let close = label(name);
            let is_close = close == "closing credits"
                || close
                    .strip_prefix("closing credits (part ")
                    .and_then(|part| part.strip_suffix(')'))
                    .is_some_and(|part| part.parse::<u16>().is_ok());
            if is_close
                && *start >= duration * 0.90
                && *start < *end
                && *credits < *start
                && start - credits <= 300.
            {
                return Some(Self {
                    credits: (credits * 1000.).round() as i64,
                    start: (start * 1000.).round() as i64,
                });
            }
        }
        None
    }

    // A label cannot override evidence that the remaining text is narrated.
    // Use raw hits before the 45% filter. Earlier dialogue can reappear in
    // a bonus retelling, but never generates a second, backwards anchor.
    pub(super) fn continues(&self, end_ms: i64, hits: &[(usize, usize)], after: usize) -> bool {
        end_ms > self.start && hits.iter().any(|&(_, p)| p >= after)
    }
}

// Pin the version and both chapter boundaries before the first checkpoint.
// Older interrupted jobs have no row and retain strict-only semantics.
pub(super) struct Rules {
    pub bonus: Option<Bonus>,
}
impl Rules {
    pub fn load(
        c: &Connection,
        key: &str,
        cursor: i64,
        chapters: &[(f64, String)],
        duration: f64,
    ) -> Result<Option<Self>> {
        if cursor == 0 {
            let bonus = Bonus::detect(chapters, duration);
            c.execute("INSERT OR IGNORE INTO alignment_rules(job,version,credits_ms,bonus_ms) VALUES(?,1,?,?)",
            params![key,bonus.map(|b| b.credits),bonus.map(|b|b.start)])?;
        }
        Ok(c.query_row(
            "SELECT credits_ms,bonus_ms,veto FROM alignment_rules WHERE job=? AND version=1",
            [key],
            |r| {
                let bonus = match (
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, bool>(2)?,
                ) {
                    (Some(credits), Some(start), false) => Some(Bonus { credits, start }),
                    _ => None,
                };
                Ok(Self { bonus })
            },
        )
        .optional()?)
    }
}

pub(super) fn eligible_voice(c: &Connection, key: &str, words: i64) -> Result<(i64, i64)> {
    let (voice, matched) = c.query_row(
        "SELECT count(*),count(first_word) FROM windows WHERE job=? AND voice",
        [key],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )?;
    if matched * 10 >= voice * 9 {
        return Ok((voice, matched));
    }
    let tail=c.query_row(
        "SELECT credits_ms,bonus_ms FROM alignment_rules WHERE job=? AND version=1 AND veto=0 AND bonus_ms IS NOT NULL AND credits_ms IS NOT NULL",
        [key],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).optional()?;
    if let Some((credits, start)) = tail {
        let (excluded, confirmed, later) = c.query_row(
            "SELECT count(*) FILTER (WHERE ms>?2 AND voice),
             count(*) FILTER (WHERE ms BETWEEN ?3-90000 AND ?3 AND voice AND last_word>=?4),
             count(*) FILTER (WHERE ms>=?2 AND first_word IS NOT NULL)
             FROM windows WHERE job=?1",
            params![key, start, credits, (words * 95 + 99) / 100],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )?;
        // Even correctly labelled extras cannot hide a truncated recording,
        // a continuing match or a large fraction of the voiced windows.
        if confirmed > 0
            && later == 0
            && excluded * 10 <= voice
            && !c
                .prepare("SELECT 1 FROM cues WHERE job=? AND ms>=? LIMIT 1")?
                .exists(params![key, start])?
        {
            return Ok((voice - excluded, matched));
        }
    }
    Ok((voice, matched))
}

pub(super) struct Window {
    pub seq: i64,
    pub ms: i64,
    pub voice: bool,
    pub marks: Marks,
    pub veto: bool,
}

impl Window {
    // The pending window was never used to seek forward. Discard it unless
    // the very next strict result is unaffected by accepting all its marks.
    pub fn confirm(&mut self, next: &Window, unchanged: bool) {
        if !unchanged
            || next.seq != self.seq + 1
            || !self
                .marks
                .last()
                .zip(next.marks.first())
                .is_some_and(|(&(a, t), &(b, u))| {
                    b > a && b - a <= 180 && self.ms + i64::from(t) < next.ms + i64::from(u)
                })
        {
            self.marks.clear()
        }
    }

    pub fn record(&self, tx: &rusqlite::Transaction<'_>, key: &str) -> Result<()> {
        if self.veto {
            tx.execute("UPDATE alignment_rules SET veto=1 WHERE job=?", [key])?;
        }
        tx.execute(
            "INSERT INTO windows VALUES(?,?,?,?,?,?)",
            params![
                key,
                self.seq,
                self.ms,
                self.voice,
                self.marks.first().map(|v| v.0 as i64),
                self.marks.last().map(|v| v.0 as i64)
            ],
        )?;
        Ok(())
    }
}
