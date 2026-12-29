//! The interpreter's operators against plain loops, and its file decoder against hostile bytes.

use super::Model;
use super::ops::{self, ConvParams};
use super::proto;
use super::tensor::Tensor;

/// A deterministic pseudo-random sequence in -1..1.
fn noise(n: usize, seed: u64) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 40) as f32 / (1u64 << 23) as f32) - 1.0
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn naive_conv(
    x: &[f32],
    (c, h, w): (usize, usize, usize),
    wt: &[f32],
    (m, cg, kh, kw): (usize, usize, usize, usize),
    bias: &[f32],
    p: &ConvParams,
) -> (Vec<f32>, usize, usize) {
    let oh = (h + p.pads[0] + p.pads[2] - (p.dilations[0] * (kh - 1) + 1)) / p.strides[0] + 1;
    let ow = (w + p.pads[1] + p.pads[3] - (p.dilations[1] * (kw - 1) + 1)) / p.strides[1] + 1;
    let mut out = vec![0.0f32; m * oh * ow];
    let mg = m / p.group;
    for mi in 0..m {
        let g = mi / mg;
        for oy in 0..oh {
            for ox in 0..ow {
                let mut acc = bias[mi];
                for ci in 0..cg {
                    for ky in 0..kh {
                        for kx in 0..kw {
                            let iy = (oy * p.strides[0] + ky * p.dilations[0]) as isize - p.pads[0] as isize;
                            let ix = (ox * p.strides[1] + kx * p.dilations[1]) as isize - p.pads[1] as isize;
                            if iy < 0 || ix < 0 || iy >= h as isize || ix >= w as isize {
                                continue;
                            }
                            let xi = (g * cg + ci) * h * w + iy as usize * w + ix as usize;
                            acc += x[xi] * wt[((mi * cg + ci) * kh + ky) * kw + kx];
                        }
                    }
                }
                out[(mi * oh + oy) * ow + ox] = acc;
            }
        }
    }
    let _ = c;
    (out, oh, ow)
}

fn check_conv(c: usize, (h, w): (usize, usize), m: usize, (kh, kw): (usize, usize), p: ConvParams) {
    let cg = c / p.group;
    let x = noise(c * h * w, 1);
    let wt = noise(m * cg * kh * kw, 2);
    let bias = noise(m, 3);
    let tx = Tensor::f(vec![1, c, h, w], x.clone()).unwrap();
    let tw = Tensor::f(vec![m, cg, kh, kw], wt.clone()).unwrap();
    let tb = Tensor::f(vec![m], bias.clone()).unwrap();
    let got = ops::conv(&tx, &tw, Some(&tb), &p).unwrap();
    let (want, oh, ow) = naive_conv(&x, (c, h, w), &wt, (m, cg, kh, kw), &bias, &p);
    assert_eq!(got.shape, vec![1, m, oh, ow]);
    let worst = got.as_f().unwrap().iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 2e-3, "c={c} m={m} k={kh}x{kw} group={} stride={:?}: worst difference {worst}", p.group, p.strides);
}

#[test]
fn convolutions_match_plain_loops() {
    let p = |strides, pads, group| ConvParams { strides, pads, dilations: [1, 1], group };
    check_conv(3, (9, 11), 4, (3, 3), p([1, 1], [1, 1, 1, 1], 1));
    check_conv(4, (10, 10), 5, (3, 3), p([2, 2], [1, 1, 1, 1], 1));
    check_conv(6, (8, 8), 6, (1, 1), p([1, 1], [0, 0, 0, 0], 1));
    check_conv(6, (9, 9), 4, (3, 3), p([1, 1], [0, 0, 0, 0], 2));
    check_conv(5, (12, 7), 5, (3, 3), p([1, 1], [1, 1, 1, 1], 5));
    check_conv(2, (12, 12), 3, (3, 3), ConvParams { strides: [1, 1], pads: [2, 2, 2, 2], dilations: [2, 2], group: 1 });
}

/// A convolution whose column matrix is several bands tall: the bands join without a seam.
#[test]
fn a_convolution_in_several_bands_is_the_same_as_one_pass() {
    check_conv(32, (86, 86), 2, (7, 7), ConvParams { strides: [1, 1], pads: [0, 0, 0, 0], dilations: [1, 1], group: 1 });
}

#[test]
fn matrix_products_match_plain_loops() {
    for (m, k, n) in [(3, 4, 5), (64, 70, 80), (1, 300, 90)] {
        let (a, b) = (noise(m * k, 4), noise(k * n, 5));
        let got = ops::matmul2(m, k, n, &a, &b).unwrap();
        for i in 0..m {
            for j in 0..n {
                let want: f32 = (0..k).map(|t| a[i * k + t] * b[t * n + j]).sum();
                assert!((got[i * n + j] - want).abs() < 1e-3, "({m}, {k}, {n}) at ({i}, {j})");
            }
        }
    }
    assert!(ops::matmul2(2, 2, 2, &[0.0; 3], &[0.0; 4]).is_err(), "sizes that do not fit");
}

#[test]
fn transposed_convolutions_match_plain_loops() {
    let (c, m, h, w, k, stride) = (3usize, 2usize, 5usize, 6usize, 3usize, 2usize);
    let x = noise(c * h * w, 6);
    let wt = noise(c * m * k * k, 7);
    let bias = noise(m, 8);
    let got = ops::conv_transpose(
        &Tensor::f(vec![1, c, h, w], x.clone()).unwrap(),
        &Tensor::f(vec![c, m, k, k], wt.clone()).unwrap(),
        Some(&Tensor::f(vec![m], bias.clone()).unwrap()),
        [stride, stride],
        [1, 1, 1, 1],
        [1, 1],
    )
    .unwrap();
    let (oh, ow) = ((h - 1) * stride + k + 1 - 2, (w - 1) * stride + k + 1 - 2);
    assert_eq!(got.shape, vec![1, m, oh, ow]);
    let mut want = vec![0.0f32; m * oh * ow];
    for mi in 0..m {
        for v in &mut want[mi * oh * ow..(mi + 1) * oh * ow] {
            *v = bias[mi];
        }
        for ci in 0..c {
            for iy in 0..h {
                for ix in 0..w {
                    for ky in 0..k {
                        for kx in 0..k {
                            let (oy, ox) = ((iy * stride + ky) as isize - 1, (ix * stride + kx) as isize - 1);
                            if oy >= 0 && ox >= 0 && (oy as usize) < oh && (ox as usize) < ow {
                                want[(mi * oh + oy as usize) * ow + ox as usize] += x[(ci * h + iy) * w + ix] * wt[((ci * m + mi) * k + ky) * k + kx];
                            }
                        }
                    }
                }
            }
        }
    }
    let worst = got.as_f().unwrap().iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst < 1e-3, "worst difference {worst}");
}

#[test]
fn padding_reflects_repeats_and_fills() {
    let x = Tensor::f(vec![1, 1, 1, 4], vec![1.0, 2.0, 3.0, 4.0]).unwrap();
    let row = |pads: [i64; 8], mode: &str, value: f32| ops::pad(&x, &pads, value, mode).unwrap().into_f().unwrap();
    assert_eq!(row([0, 0, 0, 2, 0, 0, 0, 3], "reflect", 0.0), vec![3.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 2.0, 1.0]);
    assert_eq!(row([0, 0, 0, 1, 0, 0, 0, 2], "edge", 0.0), vec![1.0, 1.0, 2.0, 3.0, 4.0, 4.0, 4.0]);
    assert_eq!(row([0, 0, 0, 1, 0, 0, 0, 1], "constant", 9.0), vec![9.0, 1.0, 2.0, 3.0, 4.0, 9.0]);
    // wrong amounts and a result too large are errors
    assert!(ops::pad(&x, &[0, 0, 0], 0.0, "constant").is_err());
    assert!(ops::pad(&x, &[0, 0, 0, 0, 0, 0, 0, i64::MAX], 0.0, "constant").is_err());
    assert!(ops::pad(&x, &[0, 0, 0, 0, 0, 0, 0, 0], 0.0, "wrap").is_err());
}

/// Whatever bytes a model file holds, loading it is an error or a graph, never a panic.
#[test]
fn hostile_model_files_are_errors() {
    assert!(Model::from_bytes(&[]).is_err(), "an empty file has no graph");
    assert!(Model::from_bytes(b"this is not a model").is_err());
    // a length that claims more bytes than the file has, and one past every limit
    assert!(proto::decode(&[0x3A, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F]).is_err());
    assert!(proto::decode(&[0x3A, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01]).is_err());
    // many nested messages
    let mut nested = Vec::new();
    for _ in 0..200 {
        nested.splice(0..0, [0x3A, nested.len().min(120) as u8]);
    }
    let _ = proto::decode(&nested);
    // random bytes, and every prefix of them
    for seed in 0..300u64 {
        let bytes: Vec<u8> = noise(1 + (seed as usize % 97), seed).iter().map(|v| ((v + 1.0) * 127.0) as u8).collect();
        let _ = proto::decode(&bytes);
        let _ = Model::from_bytes(&bytes);
        for cut in [0, bytes.len() / 2, bytes.len().saturating_sub(1)] {
            let _ = proto::decode(bytes.get(..cut).unwrap_or(&[]));
        }
    }
}

#[test]
fn a_fifo_or_a_folder_is_no_model_and_is_not_opened() {
    let dir = lcc_testkit::TempDir::new("lc-inpaint-nn-fifo");
    let fifo = dir.join("model.onnx");
    if !lcc_testkit::make_fifo(&fifo) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let got = lcc_testkit::within(10, move || Model::load(&fifo).map(|_| ())).expect("a FIFO must not be opened");
    assert!(got.is_err());
    assert!(Model::load(&dir).is_err(), "a folder");
}

#[cfg(unix)]
#[test]
fn a_model_file_past_the_size_a_model_may_have_is_refused_without_being_read_whole() {
    let dir = lcc_testkit::TempDir::new("lc-inpaint-nn-size");
    let file = dir.join("model.onnx");
    // (a sparse file: it reports a length past the limit without holding the bytes)
    let f = std::fs::File::create(&file).unwrap();
    f.set_len(proto::MAX_BYTES as u64 + 1).unwrap();
    drop(f);
    let err = Model::load(&file).map(|_| ()).unwrap_err();
    assert!(err.to_string().contains("bytes is too large"), "refused for its size, not for what is in it: {err}");
}
