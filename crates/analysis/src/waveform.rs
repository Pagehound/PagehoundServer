//! Loudness over time. This is the wire format of a recording's waveform,
//! independent of any player, screen size or paired ebook.
pub const VERSION: u8 = 1;
pub const RATE: u32 = 8_000;
pub const BUCKET_MS: u32 = 500;
/// Level 0 is this many decibels below full scale, or quieter. 255 is full scale.
pub const FLOOR_DB: f64 = -60.;
const SAMPLES: u64 = (RATE * BUCKET_MS / 1000) as u64;

/// Accumulates mono samples on the book's timeline. Tracks start at their
/// catalog offset, so a gap or a short decode never shifts what follows.
pub struct Levels {
    buckets: Vec<(f64, u32)>,
    at: u64,
}
impl Levels {
    pub fn new(seconds: f64) -> Self {
        let samples = (seconds * f64::from(RATE)).round() as u64;
        Self {
            buckets: vec![(0., 0); samples.div_ceil(SAMPLES) as usize],
            at: 0,
        }
    }
    pub fn seek(&mut self, seconds: f64) {
        self.at = (seconds * f64::from(RATE)).round() as u64;
    }
    pub fn push(&mut self, sample: i16) {
        if let Some((sum, count)) = self.buckets.get_mut((self.at / SAMPLES) as usize) {
            *sum += (f64::from(sample) / 32768.).powi(2);
            *count += 1;
        }
        self.at += 1;
    }
    pub fn finish(self) -> Vec<u8> {
        self.buckets
            .into_iter()
            .map(|(sum, count)| {
                // Silence is minus infinity, which clamps to zero.
                let db = 10. * (sum / f64::from(count.max(1))).log10();
                ((1. - db / FLOOR_DB).clamp(0., 1.) * 255.).round() as u8
            })
            .collect()
    }
}

/// Heights from 0 to 1 for a fixed number of bars. Every client documents and
/// uses this reduction, so a book keeps the same shape on each of them.
pub fn bars(levels: &[u8], count: usize) -> Vec<f64> {
    if levels.is_empty() || count == 0 {
        return vec![];
    }
    let means: Vec<f64> = (0..count)
        .map(|i| {
            let start = i * levels.len() / count;
            let end = ((i + 1) * levels.len() / count).max(start + 1);
            let part = &levels[start..end];
            part.iter().map(|v| f64::from(*v)).sum::<f64>() / part.len() as f64
        })
        .collect();
    // Narration is evenly loud over minutes. Stretch the book's own range, but
    // ignore a few silent bars and never magnify differences below 6 dB.
    let mut sorted = means.clone();
    sorted.sort_by(f64::total_cmp);
    let high = sorted[count - 1];
    let low = sorted[count / 20].min(high - 25.5);
    means
        .into_iter()
        .map(|v| 0.2 + 0.8 * ((v - low) / (high - low)).clamp(0., 1.))
        .map(|v| if high > 0. { v } else { 0. })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_follow_the_catalog_timeline() {
        let mut levels = Levels::new(2.2);
        for _ in 0..SAMPLES {
            levels.push(i16::MIN);
        }
        // The first track decoded short. The second still starts at 1.5 s.
        levels.seek(1.5);
        for _ in 0..SAMPLES {
            levels.push(3277);
        }
        // Samples past the catalog duration have no bucket.
        for _ in 0..SAMPLES * 3 {
            levels.push(33);
        }
        // Full scale, two missing halves, -20 dBFS, then about -60 dBFS.
        assert_eq!(levels.finish(), [255, 0, 0, 170, 0]);
        assert!(Levels::new(0.).finish().is_empty());
    }

    #[test]
    fn bars_keep_the_shape_at_any_width() {
        let levels: Vec<u8> = (0..1000).map(|i| if i < 500 { 90 } else { 180 }).collect();
        assert_eq!(bars(&levels, 4), [0.2, 0.2, 1., 1.]);
        assert_eq!(bars(&levels, 96).len(), 96);
        // More bars than buckets repeat a bucket instead of leaving holes.
        assert_eq!(bars(&[90, 180], 4), [0.2, 0.2, 1., 1.]);
        // A steady recording stays steady. Noise is not magnified.
        assert!(bars(&[150, 151, 150, 151], 4).iter().all(|v| *v > 0.95));
        // One silent bar does not flatten a long recording.
        let mut quiet = vec![140; 100];
        quiet[99] = 0;
        quiet[..10].fill(110);
        assert_eq!(bars(&quiet, 100)[0], 0.2);
        assert_eq!(bars(&[0, 0, 0], 2), [0., 0.]);
        assert!(bars(&[], 4).is_empty());
    }
}
