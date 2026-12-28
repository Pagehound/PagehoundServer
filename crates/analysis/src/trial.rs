//! Diagnostic only. Never produces importable markers or a successful pairing.
use super::{Engine, RATE, Word};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Instant,
};

fn windows(len: usize, seconds: usize) -> Vec<usize> {
    let end = len.saturating_sub(seconds * RATE);
    let mut starts: Vec<_> = (0..end).step_by((seconds - 1) * RATE).collect();
    starts.push(end);
    starts
}

struct Index<'a>(HashMap<&'a [String], Option<usize>>);
impl<'a> Index<'a> {
    fn new(book: &'a [Vec<String>]) -> Self {
        let mut index = HashMap::new();
        let mut offset = 0;
        for ch in book {
            for (i, key) in ch.windows(4).enumerate() {
                index
                    .entry(key)
                    .and_modify(|v| *v = None)
                    .or_insert(Some(offset + i));
            }
            offset += ch.len();
        }
        Self(index)
    }

    // Only exact four-word runs unique within the book can vote. Neighboring
    // votes allow a few omitted or extra words. Reject competing passages.
    fn anchors(&self, heard: &[Word]) -> Vec<(usize, u32)> {
        let words: Vec<_> = heard.iter().map(|w| w.s.clone()).collect();
        let mut votes: BTreeMap<isize, BTreeSet<(usize, usize)>> = BTreeMap::new();
        for (i, key) in words.windows(4).enumerate() {
            if let Some(&Some(j)) = self.0.get(key) {
                let d = j as isize - i as isize;
                for delta in d - 3..=d + 3 {
                    votes
                        .entry(delta)
                        .or_default()
                        .extend((0..4).map(|k| (i + k, j + k)));
                }
            }
        }
        let Some((&d, passage)) = votes.iter().max_by_key(|(_, v)| v.len()) else {
            return vec![];
        };
        if passage.len() < 6
            || passage.len() * 100 < heard.len() * 45
            || votes
                .iter()
                .any(|(&other, v)| other.abs_diff(d) > 8 && v.len() * 5 >= passage.len() * 4)
        {
            return vec![];
        }
        if !passage
            .iter()
            .zip(passage.iter().skip(1))
            .all(|(a, b)| a.0 < b.0 && a.1 < b.1)
        {
            return vec![];
        }
        passage.iter().map(|&(i, j)| (j, heard[i].ms)).collect()
    }
}

pub fn measure(
    book: &[Vec<String>],
    pcm: &[f32],
    primary: &mut dyn Engine,
    mut retry: Option<&mut dyn Engine>,
    seconds: usize,
    batch: usize,
) -> Result<Value> {
    let timer = Instant::now();
    let index = Index::new(book);
    let starts = windows(pcm.len(), seconds);
    let mut silent = 0;
    let mut retries = 0;
    let mut matched = 0;
    let mut empty = 0;
    let mut tokens = 0;
    let mut chain: Vec<(usize, u32)> = vec![];
    let mut discarded = 0;
    for group in starts.chunks(batch) {
        let mut offsets = Vec::new();
        let mut inputs = Vec::new();
        for &start in group {
            let samples = &pcm[start..(start + seconds * RATE).min(pcm.len())];
            if samples.iter().all(|v| v.abs() < 0.001) {
                silent += 1;
                continue;
            }
            inputs.push(samples);
            offsets.push((start / (RATE / 1000)) as u32);
        }
        if inputs.is_empty() {
            continue;
        }
        let results = primary.infer(&inputs)?;
        ensure!(results.len() == inputs.len(), "missing primary result");
        for ((mut words, samples), at) in results.into_iter().zip(inputs).zip(offsets) {
            let mut anchors = index.anchors(&words);
            if anchors.is_empty()
                && let Some(other) = retry.as_deref_mut()
            {
                retries += 1;
                words = other
                    .infer(&[samples])?
                    .pop()
                    .ok_or_else(|| anyhow::anyhow!("missing retry"))?;
                anchors = index.anchors(&words);
            }
            tokens += words.len();
            if words.is_empty() {
                empty += 1;
            }
            if anchors.is_empty() {
                continue;
            }
            let before = chain.len();
            for (i, ms) in anchors {
                if chain
                    .last()
                    .is_none_or(|&(last, time)| i > last && at + ms >= time)
                {
                    chain.push((i, at + ms));
                }
            }
            if chain.len() > before {
                matched += 1
            } else {
                discarded += 1
            }
        }
    }
    let audio = pcm.len() as f64 / RATE as f64;
    let wall = timer.elapsed().as_secs_f64();
    Ok(
        json!({"audio_s":audio,"elapsed_s":wall,"speed_x":audio/wall,"windows":starts.len(),
        "retries":retries,"near_silent":silent,"empty":empty,"words_across_windows":tokens,
        "unsupported":starts.len()-matched-silent-empty-discarded,"discarded":discarded,
        "supported":matched,"unique_timed_words":chain.len(),"first_ms":chain.first().map(|v|v.1),
        "last_ms":chain.last().map(|v|v.1)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::tokenize;
    fn words(s: &str) -> Vec<Word> {
        tokenize(s)
            .into_iter()
            .enumerate()
            .map(|(i, s)| Word {
                s,
                ms: i as u32 * 300,
            })
            .collect()
    }
    #[test]
    fn window_positions() {
        assert_eq!(windows(10, 15), [0]);
        assert_eq!(windows(29 * RATE, 15), [0, 14 * RATE]);
        assert_eq!(windows(30 * RATE, 15), [0, 14 * RATE, 15 * RATE]);
    }
    #[test]
    fn only_unique_runs_vote() {
        let s = "one two three four five six seven";
        let b = [tokenize(s)];
        let idx = Index::new(&b);
        assert_eq!(idx.anchors(&words(s)).len(), 7);
        assert!(
            idx.anchors(&words("another book has no matches here"))
                .is_empty()
        );
        assert!(
            Index::new(&[tokenize(s), tokenize(s)])
                .anchors(&words(s))
                .is_empty()
        );
    }
    struct Mock(&'static str);
    impl Engine for Mock {
        fn infer(&mut self, x: &[&[f32]]) -> Result<Vec<Vec<Word>>> {
            Ok(x.iter().map(|_| words(self.0)).collect())
        }
    }
    #[test]
    fn silence_skipped_retry_once_overlaps_deduplicated() {
        let s = "one two three four five six seven";
        let b = [tokenize(s)];
        let mut pcm = vec![0.1; 29 * RATE];
        let run = |pcm: &[f32]| measure(&b, pcm, &mut Mock(""), Some(&mut Mock(s)), 15, 2).unwrap();
        let res = run(&pcm);
        assert_eq!(res["retries"], 2);
        assert_eq!(res["unique_timed_words"], 7);
        assert_eq!(res["discarded"], 1);
        pcm.fill(0.);
        let res = run(&pcm);
        assert_eq!(res["retries"], 0);
        assert_eq!(res["near_silent"], 2);
    }
}
