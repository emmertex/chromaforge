//! The bounds a model file is held to, each at the bound and one past it, and the one activation fusion rule.

use super::fixtures::{Operator, Tensor, V, flatbuffer, model, operator_code};
use super::*;

fn refused(bytes: &[u8], want: &str) {
    let e = Model::from_bytes(bytes).err().unwrap_or_else(|| panic!("loaded, expected: {want}")).to_string();
    assert!(e.contains(want), "expected {want:?} in: {e}");
}

#[test]
fn a_tensor_has_at_most_max_elems() {
    assert_eq!(numel(&[64 << 20]), Ok(64 << 20));
    assert_eq!(numel(&[8192, 8192]), Ok(64 << 20));
    assert!(numel(&[(64 << 20) + 1]).is_err());
    assert!(numel(&[usize::MAX, 2]).is_err(), "a product that overflows");
    // ones that wrap around to a small number
    assert!(numel(&[1 << (usize::BITS / 2), 1 << (usize::BITS / 2)]).is_err());
    assert!(numel(&[usize::MAX / 2 + 5, 2]).is_err());
    let one = |n: i32| model(vec![Tensor::live(&[n])], &[0], &[0], vec![], &[]);
    assert!(Model::from_bytes(&one(64 << 20)).is_ok());
    refused(&one((64 << 20) + 1), "is too large");
}

#[test]
fn strides_filters_and_sizes_are_1_to_65536() {
    for bad in [i32::MIN, -1, 0, 65537, i32::MAX] {
        let e = usize_of(bad, "stride").expect_err("refused").to_string();
        assert!(e.contains(&format!("stride {bad} is not valid")), "{e}");
    }
    assert_eq!(usize_of(1, "stride"), Ok(1));
    assert_eq!(usize_of(65536, "stride"), Ok(65536));
}

#[test]
fn a_model_has_at_most_65536_tensors() {
    let many = |n: usize| model((0..n).map(|_| Tensor::live(&[1])).collect(), &[0], &[0], vec![], &[]);
    assert!(Model::from_bytes(&many(65536)).is_ok());
    refused(&many(65537), "65537 tensors (at most 65536)");
}

/// A chain of `n` RELUs.
fn chain(n: usize) -> Vec<u8> {
    let ops = (0..n).map(|i| Operator::new(RELU, &[i as i32], i as i32 + 1)).collect();
    model((0..=n).map(|_| Tensor::live(&[1])).collect(), &[0], &[n as i32], ops, &[])
}

#[test]
fn a_model_has_at_most_8192_operators() {
    assert_eq!(Model::from_bytes(&chain(8192)).map(|m| m.steps.len()), Ok(8192));
    refused(&chain(8193), "8193 operators (at most 8192)");
}

#[test]
fn a_model_has_at_most_8192_operator_codes() {
    let codes = |n: usize| {
        let graph = vec![Some(V::Ts(vec![])), Some(V::Ints(vec![])), Some(V::Ints(vec![])), Some(V::Ts(vec![]))];
        let codes = (0..n).map(|_| operator_code(RELU)).collect();
        flatbuffer(&[Some(V::U32(3)), Some(V::Ts(codes)), Some(V::Ts(vec![graph])), None, Some(V::Ts(vec![vec![]]))], &[])
    };
    assert!(Model::from_bytes(&codes(8192)).is_ok());
    refused(&codes(8193), "8193 operator codes (at most 8192)");
}

#[test]
fn activations_add_up_to_at_most_max_total() {
    // sixteen layers of MAX_ELEMS are MAX_TOTAL exactly; nothing is allocated until the model runs
    let big = 64 << 20;
    let layers = |one_more: bool| {
        let mut tensors = vec![Tensor::live(&[big]), Tensor::live(&[1])];
        let mut ops = Vec::new();
        for i in 0..16 {
            tensors.push(Tensor::live(&[big]));
            ops.push(Operator::new(RELU, &[0], 2 + i));
        }
        if one_more {
            tensors.push(Tensor::live(&[1]));
            ops.push(Operator::new(RELU, &[1], 18));
        }
        model(tensors, &[0, 1], &[2], ops, &[])
    };
    assert!(Model::from_bytes(&layers(false)).is_ok());
    refused(&layers(true), "activations are too large");
}

/// `[1, 1, 4, 1]` through a 1x1 convolution of weight 1 into tensor 2, then a RELU into tensor 3.
fn conv_then_relu(rest: Vec<Tensor>, outputs: &[i32], more: Vec<Operator>) -> Model {
    let mut tensors = vec![Tensor::live(&[1, 1, 4, 1]), Tensor::floats(&[1, 1, 1, 1], &[1.0])];
    tensors.extend([Tensor::live(&[1, 1, 4, 1]), Tensor::live(&[1, 1, 4, 1])]);
    tensors.extend(rest);
    let options = vec![Some(V::U8(0)), Some(V::I32(1)), Some(V::I32(1))];
    let mut ops = vec![Operator::with(CONV_2D, &[0, 1], 2, options), Operator::new(RELU, &[2], 3)];
    ops.extend(more);
    Model::from_bytes(&model(tensors, &[0], outputs, ops, &[])).expect("loads")
}

const X: [f32; 4] = [-1.0, 2.0, -3.0, 4.0];

#[test]
fn a_relu_is_fused_into_a_convolution_only_when_nothing_else_reads_its_output() {
    let relu = vec![0.0, 2.0, 0.0, 4.0];
    let alone = conv_then_relu(vec![], &[3], vec![]);
    assert_eq!(alone.steps.len(), 1, "fused");
    assert_eq!(alone.run(&[&X]), Ok(vec![relu.clone()]));
    // a second operator reads the convolution: it sees the values before the activation
    let read = conv_then_relu(vec![Tensor::live(&[1, 1, 4, 1])], &[4], vec![Operator::new(ADD, &[3, 2], 4)]);
    assert_eq!(read.steps.len(), 3);
    assert_eq!(read.run(&[&X]), Ok(vec![vec![-1.0, 4.0, -3.0, 8.0]]));
    // so does the caller, when the convolution is also an output
    let both = conv_then_relu(vec![], &[3, 2], vec![]);
    assert_eq!(both.run(&[&X]), Ok(vec![relu, X.to_vec()]));
}

#[test]
fn a_file_over_max_file_is_refused_before_it_is_read() {
    let path = std::env::temp_dir().join(format!("lcc-tflite-huge-{}.tflite", std::process::id()));
    // sparse: only the length is set
    std::fs::File::create(&path).and_then(|f| f.set_len((1 << 30) + 1)).expect("a sparse file");
    let got = Model::load(&path).err().map(|e| e.to_string());
    let _ = std::fs::remove_file(&path);
    let e = got.expect("refused");
    assert!(e.contains("is too large (1073741825 bytes)"), "{e}");
}

#[test]
fn ranks_over_four_have_no_four_dimensional_form() {
    assert_eq!(dims4(&[]), Ok([1, 1, 1, 1]));
    assert_eq!(dims4(&[2, 3, 4, 5]), Ok([2, 3, 4, 5]));
    assert!(dims4(&[1, 2, 3, 4, 5]).is_err());
}

#[test]
fn an_axis_counts_from_either_end_and_stays_inside_the_rank() {
    assert_eq!(axis(0, 3), Ok(0));
    assert_eq!(axis(2, 3), Ok(2));
    assert_eq!(axis(-1, 3), Ok(2));
    assert_eq!(axis(-3, 3), Ok(0));
    for bad in [-4, 3, i32::MIN, i32::MAX] {
        assert!(axis(bad, 3).is_err(), "{bad}");
    }
}

#[test]
fn paddings_are_0_to_65536() {
    let pad = |p: i32, out: i32| {
        let tensors = vec![Tensor::live(&[1, 1, 1, 1]), Tensor::ints(&[4, 2], &[0, 0, 0, 0, p, 0, 0, 0]), Tensor::live(&[1, 1, out, 1])];
        model(tensors, &[0], &[2], vec![Operator::new(PAD, &[0, 1], 2)], &[])
    };
    assert!(Model::from_bytes(&pad(0, 1)).is_ok());
    assert!(Model::from_bytes(&pad(65536, 65537)).is_ok());
    refused(&pad(65537, 65538), "paddings");
    refused(&pad(-1, 0), "paddings");
}
