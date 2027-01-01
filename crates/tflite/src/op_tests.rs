//! Every operator the loader takes: what it computes, with the options read from their own fields, and each model it
//! refuses.

use super::fixtures::{Data, FLOAT16, FLOAT32, INT32, Operator, Tensor, V, flatbuffer, model, operator_code};
use super::*;

type Options = Vec<Option<V>>;

fn floats(shape: &[i32], v: &[f32]) -> Tensor {
    Tensor::floats(shape, v)
}

fn ints(shape: &[i32], v: &[i32]) -> Tensor {
    Tensor::ints(shape, v)
}

fn live(shape: &[i32]) -> Tensor {
    Tensor::live(shape)
}

/// The model with tensor 0 as its input, one operator, and the last tensor as its output.
fn one(tensors: Vec<Tensor>, op: Operator) -> Result<Model> {
    let out = tensors.len() as i32 - 1;
    Model::from_bytes(&model(tensors, &[0], &[out], vec![op], &[]))
}

/// What that model computes from `x`.
fn run(tensors: Vec<Tensor>, op: Operator, x: &[f32]) -> Vec<f32> {
    let m = one(tensors, op).unwrap_or_else(|e| panic!("{e}"));
    m.run(&[x]).unwrap_or_else(|e| panic!("{e}")).swap_remove(0)
}

fn refused(tensors: Vec<Tensor>, op: Operator, want: &str) {
    let e = one(tensors, op).err().unwrap_or_else(|| panic!("loaded, expected: {want}")).to_string();
    assert!(e.contains(want), "expected {want:?} in: {e}");
}

/// `[1, 3, 4, 1]` holding 1 to 12.
const X12: [f32; 12] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0];

/// `Conv2DOptions`: VALID padding.
fn conv_options(stride: (i32, i32), dilation: (i32, i32)) -> Options {
    let (sw, sh) = stride;
    let (dw, dh) = dilation;
    vec![Some(V::U8(1)), Some(V::I32(sw)), Some(V::I32(sh)), Some(V::U8(0)), Some(V::I32(dw)), Some(V::I32(dh))]
}

/// A convolution of `[1, 3, 4, 1]` with a `(height, width)` kernel.
fn conv(kernel: (i32, i32), w: &[f32], out: (i32, i32), options: Options) -> (Vec<Tensor>, Operator) {
    let tensors = vec![live(&[1, 3, 4, 1]), floats(&[1, kernel.0, kernel.1, 1], w), live(&[1, out.0, out.1, 1])];
    (tensors, Operator::with(CONV_2D, &[0, 1], 2, options))
}

#[test]
fn convolution_reads_width_and_height_from_their_own_fields() {
    let go = |(t, op): (Vec<Tensor>, Operator)| run(t, op, &X12);
    // stride 2 across, 1 down
    assert_eq!(go(conv((1, 1), &[1.0], (3, 2), conv_options((2, 1), (1, 1)))), vec![1.0, 3.0, 5.0, 7.0, 9.0, 11.0]);
    assert_eq!(go(conv((1, 1), &[1.0], (2, 4), conv_options((1, 2), (1, 1)))), vec![1.0, 2.0, 3.0, 4.0, 9.0, 10.0, 11.0, 12.0]);
    // a kernel two wide, its second tap two columns on
    assert_eq!(go(conv((1, 2), &[1.0, 100.0], (3, 2), conv_options((1, 1), (2, 1)))), vec![301.0, 402.0, 705.0, 806.0, 1109.0, 1210.0]);
    // a kernel two high, its second tap two rows down
    assert_eq!(go(conv((2, 1), &[1.0, 100.0], (1, 4), conv_options((1, 1), (1, 2)))), vec![901.0, 1002.0, 1103.0, 1204.0]);
}

#[test]
fn convolution_refuses_what_it_cannot_run() {
    let ok = || conv_options((1, 1), (1, 1));
    let base = |w: Tensor, out: &[i32]| vec![live(&[1, 3, 4, 1]), w, live(out)];
    let unit = || floats(&[1, 1, 1, 1], &[1.0]);
    let op = |o: Options| Operator::with(CONV_2D, &[0, 1], 2, o);
    refused(base(unit(), &[1, 3, 4, 1]), Operator::new(CONV_2D, &[0, 1], 2), "CONV_2D options missing");
    refused(base(floats(&[1, 1, 1], &[1.0]), &[1, 3, 4, 1]), op(ok()), "weights must be [out, h, w, in]");
    refused(base(floats(&[1, 1, 1, 2], &[1.0, 1.0]), &[1, 3, 4, 1]), op(ok()), "weights for 2 input channels");
    refused(base(live(&[1, 1, 1, 1]), &[1, 3, 4, 1]), op(ok()), "CONV_2D weights must be a constant float tensor");
    refused(base(unit(), &[1, 3, 3, 1]), op(ok()), "the operator computes [1, 3, 4, 1]");
    refused(base(unit(), &[1, 3, 4, 1]), op(conv_options((0, 1), (1, 1))), "stride 0 is not valid");
    refused(base(unit(), &[1, 3, 4, 1]), op(conv_options((1, 0), (1, 1))), "stride 0 is not valid");
    refused(base(unit(), &[1, 3, 4, 1]), op(conv_options((1, 1), (0, 1))), "dilation 0 is not valid");
    refused(base(unit(), &[1, 3, 4, 1]), op(conv_options((1, 1), (1, 0))), "dilation 0 is not valid");
    let mut padding = ok();
    padding[0] = Some(V::U8(2));
    refused(base(unit(), &[1, 3, 4, 1]), op(padding), "padding 2");
    let mut activation = ok();
    activation[3] = Some(V::U8(9));
    refused(base(unit(), &[1, 3, 4, 1]), op(activation), "fused activation 9 is not supported");
    for (bias, want) in [(floats(&[2], &[0.0, 0.0]), "bias has 2 values for 1 channels"), (live(&[1]), "bias must be a constant float tensor")] {
        let tensors = vec![live(&[1, 3, 4, 1]), unit(), bias, live(&[1, 3, 4, 1])];
        refused(tensors, Operator::with(CONV_2D, &[0, 1, 2], 3, ok()), want);
    }
}

/// `DepthwiseConv2DOptions`: VALID padding.
fn depthwise_options(stride: (i32, i32), dilation: (i32, i32)) -> Options {
    let (sw, sh) = stride;
    let (dw, dh) = dilation;
    vec![Some(V::U8(1)), Some(V::I32(sw)), Some(V::I32(sh)), None, Some(V::U8(0)), Some(V::I32(dw)), Some(V::I32(dh))]
}

#[test]
fn depthwise_reads_width_and_height_from_their_own_fields() {
    let go = |(t, mut op): (Vec<Tensor>, Operator), options: Options| {
        op = Operator::with(DEPTHWISE_CONV_2D, &op.ins, 2, options);
        run(t, op, &X12)
    };
    let unit = |out| conv((1, 1), &[1.0], out, vec![]);
    assert_eq!(go(unit((3, 2)), depthwise_options((2, 1), (1, 1))), vec![1.0, 3.0, 5.0, 7.0, 9.0, 11.0]);
    assert_eq!(go(unit((2, 4)), depthwise_options((1, 2), (1, 1))), vec![1.0, 2.0, 3.0, 4.0, 9.0, 10.0, 11.0, 12.0]);
    let wide = conv((1, 2), &[1.0, 100.0], (3, 2), vec![]);
    assert_eq!(go(wide, depthwise_options((1, 1), (2, 1))), vec![301.0, 402.0, 705.0, 806.0, 1109.0, 1210.0]);
    let high = conv((2, 1), &[1.0, 100.0], (1, 4), vec![]);
    assert_eq!(go(high, depthwise_options((1, 1), (1, 2))), vec![901.0, 1002.0, 1103.0, 1204.0]);
}

#[test]
fn depthwise_refuses_what_it_cannot_run() {
    let ok = || depthwise_options((1, 1), (1, 1));
    let base = |w: Tensor| vec![live(&[1, 2, 2, 2]), w, live(&[1, 2, 2, 2])];
    let op = |o: Options| Operator::with(DEPTHWISE_CONV_2D, &[0, 1], 2, o);
    let weights = || floats(&[1, 1, 1, 2], &[1.0, 1.0]);
    assert!(one(base(weights()), op(ok())).is_ok());
    refused(base(weights()), Operator::new(DEPTHWISE_CONV_2D, &[0, 1], 2), "DEPTHWISE_CONV_2D options missing");
    refused(base(floats(&[2, 1, 1, 1], &[1.0, 1.0])), op(ok()), "weights must be [1, h, w, channels]");
    refused(base(floats(&[1, 1, 1, 3], &[1.0; 3])), op(ok()), "3 output channels for 2 input channels");
    refused(base(live(&[1, 1, 1, 2])), op(ok()), "DEPTHWISE_CONV_2D weights must be a constant float tensor");
    refused(base(weights()), op(depthwise_options((0, 1), (1, 1))), "stride 0 is not valid");
    refused(base(weights()), op(depthwise_options((1, 1), (1, 0))), "dilation 0 is not valid");
}

/// `TransposeConvOptions`: VALID padding.
fn tconv_options(stride: (i32, i32)) -> Options {
    vec![Some(V::U8(1)), Some(V::I32(stride.0)), Some(V::I32(stride.1)), Some(V::U8(0))]
}

/// A transposed convolution of `[1, 2, 2, 1]` (tensor 0) by the output shape of tensor 1 and the weights of tensor 2.
fn tconv(shape: Tensor, weights: Tensor, out: &[i32], options: Options) -> (Vec<Tensor>, Operator) {
    (vec![live(&[1, 2, 2, 1]), shape, weights, live(out)], Operator::with(TRANSPOSE_CONV, &[1, 2, 0], 3, options))
}

#[test]
fn transposed_convolution_reads_width_and_height_from_their_own_fields() {
    let x = [1.0, 2.0, 3.0, 4.0];
    let go = |stride, h: i32, w: i32| {
        let (t, op) = tconv(ints(&[4], &[1, h, w, 1]), floats(&[1, 1, 1, 1], &[1.0]), &[1, h, w, 1], tconv_options(stride));
        run(t, op, &x)
    };
    assert_eq!(go((2, 1), 2, 3), vec![1.0, 0.0, 2.0, 3.0, 0.0, 4.0]);
    assert_eq!(go((1, 2), 3, 2), vec![1.0, 2.0, 0.0, 0.0, 3.0, 4.0]);
}

#[test]
fn transposed_convolution_refuses_what_it_cannot_run() {
    let shape = || ints(&[4], &[1, 2, 2, 1]);
    let unit = || floats(&[1, 1, 1, 1], &[1.0]);
    let go = |s: Tensor, w: Tensor, want: &str| {
        let (t, op) = tconv(s, w, &[1, 2, 2, 1], tconv_options((1, 1)));
        refused(t, op, want);
    };
    refused(
        vec![live(&[1, 2, 2, 1]), shape(), unit(), live(&[1, 2, 2, 1])],
        Operator::new(TRANSPOSE_CONV, &[1, 2, 0], 3),
        "TRANSPOSE_CONV options missing",
    );
    go(floats(&[4], &[1.0, 2.0, 2.0, 1.0]), unit(), "TRANSPOSE_CONV output shape must be a constant int32 tensor");
    go(ints(&[3], &[2, 2, 1]), unit(), "output shape must have 4 values");
    go(shape(), floats(&[1, 1, 1], &[1.0]), "weights must be [out, h, w, in]");
    go(shape(), floats(&[2, 1, 1, 1], &[1.0, 1.0]), "don't fit input");
    go(shape(), floats(&[1, 1, 1, 2], &[1.0, 1.0]), "don't fit input");
    go(ints(&[4], &[2, 2, 2, 1]), unit(), "don't fit input");
    go(shape(), live(&[1, 1, 1, 1]), "TRANSPOSE_CONV weights must be a constant float tensor");
    let (t, op) = tconv(shape(), unit(), &[1, 2, 2, 1], tconv_options((0, 1)));
    refused(t, op, "stride 0 is not valid");
}

/// `Pool2DOptions`: VALID padding.
fn pool_options(stride: (i32, i32), filter: (i32, i32)) -> Options {
    vec![Some(V::U8(1)), Some(V::I32(stride.0)), Some(V::I32(stride.1)), Some(V::I32(filter.0)), Some(V::I32(filter.1)), Some(V::U8(0))]
}

fn pool(out: (i32, i32), options: Options) -> (Vec<Tensor>, Operator) {
    (vec![live(&[1, 3, 4, 1]), live(&[1, out.0, out.1, 1])], Operator::with(MAX_POOL_2D, &[0], 1, options))
}

#[test]
fn max_pooling_reads_width_and_height_from_their_own_fields() {
    let go = |(t, op): (Vec<Tensor>, Operator)| run(t, op, &X12);
    assert_eq!(go(pool((3, 2), pool_options((2, 1), (1, 1)))), vec![1.0, 3.0, 5.0, 7.0, 9.0, 11.0]);
    assert_eq!(go(pool((2, 4), pool_options((1, 2), (1, 1)))), vec![1.0, 2.0, 3.0, 4.0, 9.0, 10.0, 11.0, 12.0]);
    assert_eq!(go(pool((3, 3), pool_options((1, 1), (2, 1)))), vec![2.0, 3.0, 4.0, 6.0, 7.0, 8.0, 10.0, 11.0, 12.0]);
    assert_eq!(go(pool((2, 4), pool_options((1, 1), (1, 2)))), vec![5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0]);
}

#[test]
fn max_pooling_refuses_what_it_cannot_run() {
    let go = |(t, op): (Vec<Tensor>, Operator), want: &str| refused(t, op, want);
    let tensors = vec![live(&[1, 3, 4, 1]), live(&[1, 3, 4, 1])];
    refused(tensors, Operator::new(MAX_POOL_2D, &[0], 1), "MAX_POOL_2D options missing");
    go(pool((3, 4), pool_options((1, 1), (0, 1))), "filter 0 is not valid");
    go(pool((3, 4), pool_options((1, 1), (1, 0))), "filter 0 is not valid");
    go(pool((3, 4), pool_options((0, 1), (1, 1))), "stride 0 is not valid");
    go(pool((3, 4), pool_options((1, 0), (1, 1))), "stride 0 is not valid");
    go(pool((3, 3), pool_options((1, 1), (1, 1))), "the operator computes [1, 3, 4, 1]");
}

#[test]
fn activations_compute_their_function() {
    let x = [-7.0, -0.5, 0.5, 7.0];
    let go = |code| run(vec![live(&[4]), live(&[4])], Operator::new(code, &[0], 1), &x);
    assert_eq!(go(RELU), vec![0.0, 0.0, 0.5, 7.0]);
    assert_eq!(go(RELU6), vec![0.0, 0.0, 0.5, 6.0]);
    assert_eq!(go(RELU_N1_TO_1), vec![-1.0, -0.5, 0.5, 1.0]);
    let logistic = go(LOGISTIC);
    for (got, v) in logistic.iter().zip(&x) {
        assert!((got - 1.0 / (1.0 + (-v).exp())).abs() < 1e-6, "{logistic:?}");
    }
    for code in [RELU, RELU6, RELU_N1_TO_1, LOGISTIC] {
        refused(vec![live(&[4]), live(&[2, 2])], Operator::new(code, &[0], 1), "the operator computes [4]");
    }
}

#[test]
fn elementwise_operators_compute_and_refuse_shapes_that_do_not_broadcast() {
    let x = [-1.0, 2.0, -3.0, 4.0];
    let tensors = |other: Tensor, out: &[i32]| vec![live(&[2, 2]), other, live(out)];
    let go = |code, options: Option<Options>, other: &[f32]| {
        let op = match options {
            Some(o) => Operator::with(code, &[0, 1], 2, o),
            None => Operator::new(code, &[0, 1], 2),
        };
        run(tensors(floats(&[2], other), &[2, 2]), op, &x)
    };
    assert_eq!(go(ADD, None, &[10.0, 100.0]), vec![9.0, 102.0, 7.0, 104.0]);
    assert_eq!(go(MUL, None, &[10.0, 100.0]), vec![-10.0, 200.0, -30.0, 400.0]);
    assert_eq!(go(PRELU, None, &[0.5, 0.25]), vec![-0.5, 2.0, -1.5, 4.0]);
    // the fused activation of an addition is its options' first field
    assert_eq!(go(ADD, Some(vec![Some(V::U8(1))]), &[0.0, 1.0]), vec![0.0, 3.0, 0.0, 5.0]);
    // the smaller operand may come first
    let swapped = run(tensors(floats(&[2], &[10.0, 100.0]), &[2, 2]), Operator::new(ADD, &[1, 0], 2), &x);
    assert_eq!(swapped, vec![9.0, 102.0, 7.0, 104.0]);
    for code in [ADD, MUL, PRELU] {
        refused(tensors(floats(&[3], &[1.0; 3]), &[2, 2]), Operator::new(code, &[0, 1], 2), "don't broadcast");
        refused(tensors(floats(&[2], &[1.0; 2]), &[4]), Operator::new(code, &[0, 1], 2), "the operator computes [2, 2]");
    }
}

fn pad(pads: Tensor, out: &[i32]) -> (Vec<Tensor>, Operator) {
    (vec![live(&[1, 2]), pads, live(out)], Operator::new(PAD, &[0, 1], 2))
}

#[test]
fn padding_adds_zeros_before_and_after() {
    let (t, op) = pad(ints(&[2, 2], &[1, 0, 2, 1]), &[2, 5]);
    assert_eq!(run(t, op, &[7.0, 8.0]), vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 7.0, 8.0, 0.0]);
    let go = |pads: Tensor, out: &[i32], want: &str| {
        let (t, op) = pad(pads, out);
        refused(t, op, want);
    };
    go(floats(&[2, 2], &[0.0; 4]), &[1, 2], "PAD paddings must be a constant int32 tensor");
    go(ints(&[1, 2], &[0, 0]), &[1, 2], "paddings [0, 0] for rank 2");
    go(ints(&[2, 2], &[0, 0, -1, 0]), &[1, 2], "paddings [0, 0, -1, 0] for rank 2");
    go(ints(&[2, 2], &[0, 0, 0, 1]), &[1, 2], "the operator computes [1, 3]");
}

fn transpose(perm: Tensor, out: &[i32]) -> (Vec<Tensor>, Operator) {
    (vec![live(&[1, 2, 3]), perm, live(out)], Operator::new(TRANSPOSE, &[0, 1], 2))
}

#[test]
fn transposing_reorders_the_axes() {
    let x = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    let (t, op) = transpose(ints(&[3], &[0, 2, 1]), &[1, 3, 2]);
    assert_eq!(run(t, op, &x), vec![1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
    let go = |perm: Tensor, out: &[i32], want: &str| {
        let (t, op) = transpose(perm, out);
        refused(t, op, want);
    };
    go(floats(&[3], &[0.0, 1.0, 2.0]), &[1, 2, 3], "TRANSPOSE permutation must be a constant int32 tensor");
    go(ints(&[2], &[0, 1]), &[1, 2, 3], "permutation [0, 1] for rank 3");
    go(ints(&[3], &[0, 1, 1]), &[1, 2, 3], "repeats an axis");
    go(ints(&[3], &[0, 1, 3]), &[1, 2, 3], "axis 3 out of range");
    go(ints(&[3], &[0, 2, 1]), &[1, 2, 3], "the operator computes [1, 3, 2]");
}

/// `SoftmaxOptions`.
fn softmax_options(beta: f32) -> Options {
    vec![Some(V::U32(beta.to_bits()))]
}

#[test]
fn softmax_normalizes_the_last_axis() {
    let x = [0.0, 0.0, 0.0, 3f32.ln()];
    let tensors = || vec![live(&[1, 1, 2, 2]), live(&[1, 1, 2, 2])];
    let go = |beta| run(tensors(), Operator::with(SOFTMAX, &[0], 1, softmax_options(beta)), &x);
    for (beta, want) in [(1.0, [0.5, 0.5, 0.25, 0.75]), (2.0, [0.5, 0.5, 0.1, 0.9])] {
        let got = go(beta);
        assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "beta {beta}: {got:?}");
    }
    refused(tensors(), Operator::new(SOFTMAX, &[0], 1), "SOFTMAX options missing");
    refused(vec![live(&[1, 1, 2, 2]), live(&[4])], Operator::with(SOFTMAX, &[0], 1, softmax_options(1.0)), "the operator computes [1, 1, 2, 2]");
}

fn sum(axes: Tensor, out: &[i32], keep: bool) -> (Vec<Tensor>, Operator) {
    let op = Operator::with(SUM, &[0, 1], 2, vec![Some(V::U8(u8::from(keep)))]);
    (vec![live(&[1, 2, 3]), axes, live(out)], op)
}

#[test]
fn summing_drops_or_keeps_the_summed_axes() {
    let x = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    let go = |axes: &[i32], out: &[i32], keep| {
        let (t, op) = sum(ints(&[axes.len() as i32], axes), out, keep);
        run(t, op, &x)
    };
    assert_eq!(go(&[2], &[1, 2], false), vec![6.0, 15.0]);
    assert_eq!(go(&[-1], &[1, 2, 1], true), vec![6.0, 15.0]);
    assert_eq!(go(&[1], &[1, 3], false), vec![5.0, 7.0, 9.0]);
    assert_eq!(go(&[1, 2], &[1], false), vec![21.0]);
    let bad = |axes: Tensor, out: &[i32], want: &str| {
        let (t, op) = sum(axes, out, false);
        refused(t, op, want);
    };
    bad(floats(&[1], &[2.0]), &[1, 2], "SUM axes must be a constant int32 tensor");
    bad(ints(&[1], &[3]), &[1, 2], "axis 3 out of range for rank 3");
    bad(ints(&[1], &[-4]), &[1, 2], "axis -4 out of range for rank 3");
    bad(ints(&[1], &[2]), &[1, 2, 1], "the operator computes [1, 2]");
}

/// A resize of `[1, 1, w, 1]` to `[1, 1, ow, 1]`; `ResizeBilinearOptions` holds its flags in fields 2 and 3,
/// `ResizeNearestNeighborOptions` in 0 and 1.
fn resize(code: i32, w: i32, ow: i32, align_corners: bool, half_pixel: bool) -> (Vec<Tensor>, Operator) {
    let flags = [Some(V::U8(u8::from(align_corners))), Some(V::U8(u8::from(half_pixel)))];
    let options = if code == RESIZE_BILINEAR { [None, None].into_iter().chain(flags).collect() } else { flags.into_iter().collect() };
    (vec![live(&[1, 1, w, 1]), ints(&[2], &[1, ow]), live(&[1, 1, ow, 1])], Operator::with(code, &[0, 1], 2, options))
}

#[test]
fn resizing_reads_each_flag_from_its_own_field() {
    let go = |code, align, half, x: &[f32], ow| {
        let (t, op) = resize(code, x.len() as i32, ow, align, half);
        run(t, op, x)
    };
    assert_eq!(go(RESIZE_BILINEAR, false, true, &[0.0, 4.0], 4), vec![0.0, 1.0, 3.0, 4.0]);
    assert_eq!(go(RESIZE_BILINEAR, false, false, &[0.0, 4.0], 4), vec![0.0, 2.0, 4.0, 4.0]);
    assert_eq!(go(RESIZE_BILINEAR, true, false, &[0.0, 3.0], 4), vec![0.0, 1.0, 2.0, 3.0]);
    assert_eq!(go(RESIZE_NEAREST_NEIGHBOR, false, false, &[0.0, 3.0, 6.0], 5), vec![0.0, 0.0, 3.0, 3.0, 6.0]);
    assert_eq!(go(RESIZE_NEAREST_NEIGHBOR, true, false, &[0.0, 3.0, 6.0], 5), vec![0.0, 3.0, 3.0, 6.0, 6.0]);
    assert_eq!(go(RESIZE_NEAREST_NEIGHBOR, false, true, &[0.0, 3.0, 6.0], 5), vec![0.0, 0.0, 3.0, 6.0, 6.0]);
}

#[test]
fn resizing_refuses_what_it_cannot_run() {
    for code in [RESIZE_BILINEAR, RESIZE_NEAREST_NEIGHBOR] {
        let op = || Operator::new(code, &[0, 1], 2);
        let go = |x: &[i32], size: Tensor, out: &[i32], want: &str| refused(vec![live(x), size, live(out)], op(), want);
        go(&[1, 1, 2, 1], floats(&[2], &[1.0, 4.0]), &[1, 1, 4, 1], "resize size must be a constant int32 tensor");
        go(&[1, 1, 2, 1], ints(&[1], &[4]), &[1, 1, 4, 1], "resize size must have 2 values");
        go(&[1, 2, 1], ints(&[2], &[1, 4]), &[1, 1, 4, 1], "resize input must be 4-D");
        go(&[1, 1, 2, 1], ints(&[2], &[0, 4]), &[1, 1, 4, 1], "size 0 is not valid");
        go(&[1, 1, 2, 1], ints(&[2], &[1, 65537]), &[1, 1, 4, 1], "size 65537 is not valid");
        go(&[1, 1, 2, 1], ints(&[2], &[1, 4]), &[1, 1, 3, 1], "the operator computes [1, 1, 4, 1]");
    }
}

/// `ConcatenationOptions`.
fn concat_options(axis: i32, activation: u8) -> Options {
    vec![Some(V::I32(axis)), Some(V::U8(activation))]
}

#[test]
fn concatenation_joins_along_its_axis() {
    let x = [1.0, -2.0, 3.0, -4.0];
    let go = |axis, activation, out: &[i32]| {
        let t = vec![live(&[2, 2]), floats(&[2, 2], &[5.0, 6.0, 7.0, 8.0]), live(out)];
        run(t, Operator::with(CONCATENATION, &[0, 1], 2, concat_options(axis, activation)), &x)
    };
    assert_eq!(go(0, 0, &[4, 2]), vec![1.0, -2.0, 3.0, -4.0, 5.0, 6.0, 7.0, 8.0]);
    assert_eq!(go(1, 0, &[2, 4]), vec![1.0, -2.0, 5.0, 6.0, 3.0, -4.0, 7.0, 8.0]);
    assert_eq!(go(-1, 1, &[2, 4]), vec![1.0, 0.0, 5.0, 6.0, 3.0, 0.0, 7.0, 8.0]);
}

#[test]
fn concatenation_refuses_what_it_cannot_run() {
    let t = |other: &[i32], out: &[i32]| {
        let n = other.iter().product::<i32>() as usize;
        vec![live(&[2, 2]), floats(other, &vec![0.0; n]), live(out)]
    };
    let op = |axis| Operator::with(CONCATENATION, &[0, 1], 2, concat_options(axis, 0));
    refused(t(&[2, 2], &[4, 2]), Operator::new(CONCATENATION, &[0, 1], 2), "CONCATENATION options missing");
    refused(t(&[2, 2], &[4, 2]), op(2), "axis 2 out of range for rank 2");
    refused(t(&[2, 3], &[4, 2]), op(0), "can't concatenate [2, 3] with [2, 2] on axis 0");
    refused(t(&[4], &[4, 2]), op(0), "can't concatenate [4] with [2, 2] on axis 0");
    refused(t(&[2, 2], &[2, 4]), op(0), "the operator computes [4, 2]");
}

#[test]
fn constants_are_dequantized_and_reshaped_at_load() {
    // 1, -2 and 0.5 in half precision
    let half = || Tensor::new(&[3], FLOAT16, Data::Bytes(vec![0x00, 0x3c, 0x00, 0xc0, 0x00, 0x38]));
    for code in [DEQUANTIZE, RESHAPE] {
        let t = vec![live(&[3]), half(), live(&[3]), live(&[3])];
        let ops = vec![Operator::new(code, &[1], 2), Operator::new(ADD, &[0, 2], 3)];
        let m = Model::from_bytes(&model(t, &[0], &[3], ops, &[])).unwrap();
        assert_eq!(m.steps.len(), 1, "the constant takes no step");
        assert_eq!(m.run(&[&[10.0, 20.0, 30.0]]), Ok(vec![vec![11.0, 18.0, 30.5]]));
        refused(vec![live(&[3]), half(), live(&[2])], Operator::new(code, &[1], 2), "3 values reshaped to [2]");
        refused(vec![live(&[2]), ints(&[2], &[1, 2]), live(&[2])], Operator::new(code, &[1], 2), "only constant float16 tensors can be dequantized");
    }
    // a computed tensor is copied
    assert_eq!(run(vec![live(&[2, 2]), live(&[4])], Operator::new(RESHAPE, &[0], 1), &[1.0, 2.0, 3.0, 4.0]), vec![1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn the_graph_is_checked() {
    let relu = |ins: &[i32], out| Operator::new(RELU, ins, out);
    let two = || vec![live(&[1]), live(&[1])];
    let mut outs = relu(&[0], 1);
    outs.outs = vec![1, 0];
    refused(two(), outs, "operator 0 (RELU) has 2 outputs");
    refused(vec![live(&[1]), Tensor::new(&[1], INT32, Data::Live)], relu(&[0], 1), "output t1 is not float32");
    refused(vec![live(&[1]), floats(&[1], &[1.0])], relu(&[0], 1), "output t1 is written twice");
    refused(two(), relu(&[0], 0), "output t0 is written twice");
    refused(vec![live(&[1]), live(&[1]), live(&[1])], relu(&[1], 2), "operand 1 (t1) is used before it is computed");
    refused(two(), relu(&[2], 1), "tensor index 2 out of range");
    refused(two(), relu(&[-1], 1), "tensor index -1 out of range");
    refused(two(), relu(&[0], 2), "tensor index 2 out of range");
    refused(two(), Operator::new(32, &[0], 1), "operator CUSTOM is not supported");

    let load = |tensors: Vec<Tensor>, inputs: &[i32], outputs: &[i32], want: &str| {
        let e = Model::from_bytes(&model(tensors, inputs, outputs, vec![], &[])).err().expect(want).to_string();
        assert!(e.contains(want), "expected {want:?} in: {e}");
    };
    load(two(), &[0], &[1], "output t1 is never computed");
    load(two(), &[2], &[0], "tensor index 2 out of range");
    load(two(), &[0], &[-1], "tensor index -1 out of range");
    load(vec![Tensor::new(&[1], FLOAT16, Data::Live)], &[0], &[0], "input t0 is not float32");
    load(vec![Tensor::new(&[2], FLOAT32, Data::Bytes(vec![0; 7]))], &[], &[], "7 bytes of data for shape [2]");
    load(vec![Tensor::new(&[1], 9, Data::Bytes(vec![0; 4]))], &[], &[], "type 9 is not supported");
    load(vec![live(&[1, -1])], &[0], &[0], "dynamic or negative dimension -1");
    load(vec![live(&[1; 9])], &[0], &[0], "has rank 9");
    assert!(Model::from_bytes(&model(vec![live(&[1; 8])], &[0], &[0], vec![], &[])).is_ok());
}

#[test]
fn a_file_without_a_graph_or_an_operator_code_is_refused() {
    let file = |subgraphs: Vec<Options>| {
        let root = [Some(V::U32(3)), Some(V::Ts(vec![operator_code(RELU)])), Some(V::Ts(subgraphs)), None, Some(V::Ts(vec![vec![]]))];
        flatbuffer(&root, &[])
    };
    let e = Model::from_bytes(&file(vec![])).err().expect("refused").to_string();
    assert!(e.contains("no subgraph"), "{e}");
    let tensor = || vec![Some(V::Ints(vec![1])), Some(V::U8(FLOAT32)), Some(V::U32(0)), Some(V::Str("t".into()))];
    let op = vec![Some(V::U32(1)), Some(V::Ints(vec![0])), Some(V::Ints(vec![1])), None, None];
    let graph = vec![Some(V::Ts(vec![tensor(), tensor()])), Some(V::Ints(vec![0])), Some(V::Ints(vec![1])), Some(V::Ts(vec![op]))];
    let e = Model::from_bytes(&file(vec![graph])).err().expect("refused").to_string();
    assert!(e.contains("operator code index out of range"), "{e}");
    // a tensor whose buffer is past the end of the list
    let lost = vec![Some(V::Ints(vec![1])), Some(V::U8(FLOAT32)), Some(V::U32(7)), Some(V::Str("t".into()))];
    let graph = vec![Some(V::Ts(vec![lost])), Some(V::Ints(vec![0])), Some(V::Ints(vec![0])), Some(V::Ts(vec![]))];
    let e = Model::from_bytes(&file(vec![graph])).err().expect("refused").to_string();
    assert!(e.contains("buffer 7 out of range"), "{e}");
}
