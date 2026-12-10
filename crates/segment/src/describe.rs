use crate::owl::{self, Detection, Owl, OwlEncoded};
use crate::{Prediction, Result, Sam2, Sam2Encoded};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {

    pub threshold: f32,

    pub relative: f32,

    pub iou: f32,

    pub max: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self { threshold: 0.1, relative: 0.25, iou: 0.5, max: 24 }
    }
}

pub fn boxes(dets: Vec<Detection>, p: &Params) -> Vec<Detection> {
    let best = dets.iter().map(|d| d.score).filter(|s| s.is_finite()).fold(0.0f32, f32::max);
    owl::select(dets, p.threshold.max(best * p.relative), p.iou, p.max)
}

pub fn union(masks: &[Vec<f32>]) -> Option<Vec<f32>> {
    let first = masks.first()?;
    let mut out = first.clone();
    for m in masks.iter().skip(1) {
        out.iter_mut().zip(m).for_each(|(o, v)| *o = o.max(*v));
    }
    Some(out)
}

pub fn describe(owl: &Owl, owl_enc: &OwlEncoded, sam: &Sam2, sam_enc: &Sam2Encoded, text: &str, p: &Params) -> Result<Option<Prediction>> {
    let queries = owl::queries(text);
    if queries.is_empty() {
        return Ok(None);
    }
    let found = boxes(owl.detect(owl_enc, &queries)?, p);
    log::info!(
        "describe {text:?}: {} box(es){}",
        found.len(),
        found.iter().map(|d| format!(" {:.2}@[{:.2} {:.2} {:.2} {:.2}]", d.score, d.rect[0], d.rect[1], d.rect[2], d.rect[3])).collect::<String>()
    );
    let Some(score) = found.first().map(|d| d.score) else { return Ok(None) };
    let masks = found.iter().map(|d| sam.segment_box(sam_enc, d.rect, &[]).map(|m| m.logits)).collect::<Result<Vec<_>>>()?;
    Ok(union(&masks).map(|logits| Prediction { logits, score }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_keep_the_clear_matches() {
        let d = |x: f32, score: f32| Detection { rect: [x, 0.0, x + 0.1, 0.1], score, query: 0 };
        let p = Params::default();

        let kept = boxes(vec![d(0.0, 0.8), d(0.005, 0.7), d(0.3, 0.3), d(0.6, 0.15)], &p);
        assert_eq!(kept.iter().map(|k| k.score).collect::<Vec<_>>(), [0.8, 0.3]);

        assert_eq!(boxes(vec![d(0.0, 0.12), d(0.5, 0.05)], &p).len(), 1);
        assert!(boxes(vec![d(0.0, 0.05)], &p).is_empty());
        assert!(boxes(Vec::new(), &p).is_empty());
    }

    #[test]
    fn union_takes_the_most_confident() {
        assert_eq!(union(&[vec![-1.0, 2.0, -3.0], vec![1.0, -2.0, -4.0]]), Some(vec![1.0, 2.0, -3.0]));
        assert_eq!(union(&[]), None);
    }
}
