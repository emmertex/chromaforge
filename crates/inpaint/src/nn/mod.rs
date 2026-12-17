//! A small pure-Rust ONNX runner for the two inpainting networks (MI-GAN and LaMa): it reads the `.onnx` file, keeps
//! the weights as plain float arrays and runs the graph on the CPU, one operator at a time. Only the operators these
//! networks are made of are understood; anything else is an error naming it. No C or C++ runtime is involved.
//!
//! A model file is untrusted input: the decoder is bounded ([`proto`]), every tensor size is capped
//! ([`tensor::MAX_ELEMS`]), and every operator checks its shapes and indices, so a bad file is an `Err`, never a panic.

pub mod ops;
pub mod proto;
pub mod tensor;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use proto::{Attr, Graph, Node};
use tensor::{Data, NnError, Result, Tensor, err};

pub use tensor::{NnError as Error, Tensor as Value};

/// A loaded model.
#[derive(Debug)]
pub struct Model {
    nodes: Vec<Node>,
    initializers: HashMap<String, Arc<Tensor>>,
    inputs: Vec<String>,
    outputs: Vec<String>,
    /// The index of the last node that reads each tensor (so intermediate results are freed as soon as they are done).
    last_use: HashMap<String, usize>,
}

impl Model {
    /// Read the model at `path`.
    pub fn load(path: &Path) -> Result<Self> {
        use std::io::Read;
        let file = std::fs::File::open(path).map_err(|e| NnError(format!("cannot open the model: {e}")))?;
        let mut bytes = Vec::new();
        file.take(proto::MAX_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|e| NnError(format!("cannot read the model: {e}")))?;
        Self::from_bytes(&bytes)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let Graph { nodes, initializers, inputs, outputs } = proto::decode(bytes)?;
        let mut last_use = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            for name in &n.inputs {
                last_use.insert(name.clone(), i);
            }
        }
        Ok(Self { nodes, initializers: initializers.into_iter().map(|(k, v)| (k, Arc::new(v))).collect(), inputs, outputs, last_use })
    }

    /// The names of the tensors the caller must provide.
    pub fn inputs(&self) -> &[String] {
        &self.inputs
    }

    pub fn outputs(&self) -> &[String] {
        &self.outputs
    }

    /// Run the model. `stop` is polled between operators; returns the outputs in the model's order.
    pub fn run(&self, feeds: Vec<(&str, Tensor)>, stop: &(dyn Fn() -> bool + Sync)) -> Result<Vec<Tensor>> {
        let mut values: HashMap<&str, Arc<Tensor>> = HashMap::new();
        for (name, t) in feeds {
            let Some(declared) = self.inputs.iter().find(|n| n.as_str() == name) else { return err(format!("the model has no input {name}")) };
            values.insert(declared.as_str(), Arc::new(t));
        }
        for name in &self.inputs {
            if !values.contains_key(name.as_str()) {
                return err(format!("input {name} was not given"));
            }
        }
        for (i, node) in self.nodes.iter().enumerate() {
            if stop() {
                return err("cancelled");
            }
            let mut ins: Vec<Option<Arc<Tensor>>> = Vec::with_capacity(node.inputs.len());
            for name in &node.inputs {
                if name.is_empty() {
                    ins.push(None);
                    continue;
                }
                let t = values.get(name.as_str()).or_else(|| self.initializers.get(name)).cloned();
                match t {
                    Some(t) => ins.push(Some(t)),
                    None => return err(format!("{} reads {name}, which nothing makes", node.op)),
                }
            }
            // free what this was the last to read, before the result needs the memory
            for name in &node.inputs {
                if self.last_use.get(name) == Some(&i) && !self.outputs.contains(name) {
                    values.remove(name.as_str());
                }
            }
            let outs = eval(node, ins).map_err(|e| NnError(format!("{} ({}): {e}", node.op, node.outputs.first().map_or("", String::as_str))))?;
            for (name, t) in node.outputs.iter().zip(outs) {
                if !name.is_empty() {
                    values.insert(name.as_str(), Arc::new(t));
                }
            }
        }
        self.outputs
            .iter()
            .map(|n| {
                values
                    .get(n.as_str())
                    .or_else(|| self.initializers.get(n))
                    .map(|t| (**t).clone())
                    .ok_or_else(|| NnError(format!("output {n} was not made")))
            })
            .collect()
    }
}

fn arg(ins: &[Option<Arc<Tensor>>], i: usize) -> Result<&Arc<Tensor>> {
    ins.get(i).and_then(Option::as_ref).map_or_else(|| err(format!("missing input {i}")), Ok)
}

fn opt_arg(ins: &[Option<Arc<Tensor>>], i: usize) -> Option<&Arc<Tensor>> {
    ins.get(i).and_then(Option::as_ref)
}

/// Take input `i` by value: no copy when this operator was the last to read it.
fn take_arg(ins: &mut [Option<Arc<Tensor>>], i: usize) -> Result<Tensor> {
    match ins.get_mut(i).and_then(Option::take) {
        Some(t) => Ok(Arc::try_unwrap(t).unwrap_or_else(|shared| (*shared).clone())),
        None => err(format!("missing input {i}")),
    }
}

fn attr_i(n: &Node, name: &str, default: i64) -> i64 {
    match n.attrs.get(name) {
        Some(Attr::I(v)) => *v,
        _ => default,
    }
}

fn attr_f(n: &Node, name: &str, default: f32) -> f32 {
    match n.attrs.get(name) {
        Some(Attr::F(v)) => *v,
        _ => default,
    }
}

fn attr_s<'a>(n: &'a Node, name: &str, default: &'a str) -> &'a str {
    match n.attrs.get(name) {
        Some(Attr::S(v)) => v,
        _ => default,
    }
}

fn attr_ints<'a>(n: &'a Node, name: &str) -> Option<&'a [i64]> {
    match n.attrs.get(name) {
        Some(Attr::Ints(v)) => Some(v),
        _ => None,
    }
}

fn two(v: Option<&[i64]>, default: usize) -> Result<[usize; 2]> {
    let Some(v) = v else { return Ok([default; 2]) };
    match v {
        [a, b] if *a >= 0 && *b >= 0 => Ok([*a as usize, *b as usize]),
        _ => err("unsupported convolution attribute"),
    }
}

fn four(v: Option<&[i64]>) -> Result<[usize; 4]> {
    let Some(v) = v else { return Ok([0; 4]) };
    match v {
        [a, b, c, d] if v.iter().all(|&p| p >= 0) => Ok([*a as usize, *b as usize, *c as usize, *d as usize]),
        _ => err("unsupported convolution padding"),
    }
}

fn eval(node: &Node, mut ins: Vec<Option<Arc<Tensor>>>) -> Result<Vec<Tensor>> {
    let one = |t: Result<Tensor>| t.map(|t| vec![t]);
    match node.op.as_str() {
        "Constant" => match node.attrs.get("value") {
            Some(Attr::T(t)) => Ok(vec![t.clone()]),
            _ => match (node.attrs.get("value_float"), node.attrs.get("value_int"), node.attrs.get("value_ints"), node.attrs.get("value_floats")) {
                (Some(Attr::F(v)), ..) => one(Tensor::f(Vec::new(), vec![*v])),
                (_, Some(Attr::I(v)), ..) => one(Tensor::i(Vec::new(), vec![*v])),
                (_, _, Some(Attr::Ints(v)), _) => one(Tensor::i(vec![v.len()], v.clone())),
                (_, _, _, Some(Attr::Floats(v))) => one(Tensor::f(vec![v.len()], v.clone())),
                _ => err("a Constant with no value"),
            },
        },
        "Identity" => Ok(vec![take_arg(&mut ins, 0)?]),
        "Add" | "Sub" | "Mul" | "Div" => one(ops::binary(&node.op, arg(&ins, 0)?, arg(&ins, 1)?)),
        "Relu" => one(ops::unary(arg(&ins, 0)?, |x| x.max(0.0))),
        "LeakyRelu" => {
            let a = attr_f(node, "alpha", 0.01);
            one(ops::unary(arg(&ins, 0)?, move |x| if x < 0.0 { x * a } else { x }))
        }
        "Sigmoid" => one(ops::unary(arg(&ins, 0)?, |x| 1.0 / (1.0 + (-x).exp()))),
        "Sin" => one(ops::unary(arg(&ins, 0)?, f32::sin)),
        "Cos" => one(ops::unary(arg(&ins, 0)?, f32::cos)),
        "Sqrt" => one(ops::unary(arg(&ins, 0)?, f32::sqrt)),
        "Round" => one(ops::unary(arg(&ins, 0)?, f32::round_ties_even)),
        "Neg" => one(ops::neg(arg(&ins, 0)?)),
        "Clip" => {
            let scalar = |t: Option<&Arc<Tensor>>| -> Result<Option<f32>> {
                match t {
                    None => Ok(None),
                    Some(t) => Ok(t.as_f()?.first().copied()),
                }
            };
            one(ops::clip(arg(&ins, 0)?, scalar(opt_arg(&ins, 1))?, scalar(opt_arg(&ins, 2))?))
        }
        "Cast" => one(ops::cast(arg(&ins, 0)?, attr_i(node, "to", 1))),
        "Shape" => one(ops::shape_of(arg(&ins, 0)?)),
        "Reshape" => {
            if attr_i(node, "allowzero", 0) != 0 {
                return err("Reshape with allowzero is not supported");
            }
            {
                let shape = arg(&ins, 1)?.ints()?;
                one(ops::reshape(take_arg(&mut ins, 0)?, &shape))
            }
        }
        "Unsqueeze" => {
            let axes = match opt_arg(&ins, 1) {
                Some(t) => t.ints()?,
                None => attr_ints(node, "axes").map(<[i64]>::to_vec).unwrap_or_default(),
            };
            one(ops::unsqueeze(take_arg(&mut ins, 0)?, &axes))
        }
        "Squeeze" => {
            let axes = match opt_arg(&ins, 1) {
                Some(t) => Some(t.ints()?),
                None => attr_ints(node, "axes").map(<[i64]>::to_vec),
            };
            one(ops::squeeze(take_arg(&mut ins, 0)?, axes.as_deref()))
        }
        "Transpose" => one(ops::transpose(arg(&ins, 0)?, attr_ints(node, "perm"))),
        "Slice" => {
            let starts = arg(&ins, 1)?.ints()?;
            let ends = arg(&ins, 2)?.ints()?;
            let axes = opt_arg(&ins, 3).map(|t| t.ints()).transpose()?;
            let steps = opt_arg(&ins, 4).map(|t| t.ints()).transpose()?;
            one(ops::slice(arg(&ins, 0)?, &starts, &ends, axes.as_deref(), steps.as_deref()))
        }
        "Gather" => one(ops::gather(arg(&ins, 0)?, arg(&ins, 1)?, attr_i(node, "axis", 0))),
        "Concat" => {
            let parts: Vec<&Tensor> = ins.iter().filter_map(|t| t.as_deref()).collect();
            one(ops::concat(&parts, attr_i(node, "axis", 0)))
        }
        "ConstantOfShape" => {
            let value = match node.attrs.get("value") {
                Some(Attr::T(t)) => Some(t),
                _ => None,
            };
            one(ops::constant_of_shape(&arg(&ins, 0)?.ints()?, value))
        }
        "Range" => one(ops::range(arg(&ins, 0)?, arg(&ins, 1)?, arg(&ins, 2)?)),
        "Pad" => {
            if opt_arg(&ins, 3).is_some() {
                return err("Pad with axes is not supported");
            }
            let value = match opt_arg(&ins, 2) {
                Some(t) => t.as_f()?.first().copied().unwrap_or(0.0),
                None => 0.0,
            };
            one(ops::pad(arg(&ins, 0)?, &arg(&ins, 1)?.ints()?, value, attr_s(node, "mode", "constant")))
        }
        "MatMul" => one(ops::matmul(arg(&ins, 0)?, arg(&ins, 1)?)),
        "Einsum" => match attr_s(node, "equation", "") {
            "ij,jk->ik" => one(ops::matmul(arg(&ins, 0)?, arg(&ins, 1)?)),
            e => err(format!("Einsum {e} is not supported")),
        },
        "Conv" => {
            if !matches!(attr_s(node, "auto_pad", "NOTSET"), "NOTSET" | "") {
                return err("Conv with auto_pad is not supported");
            }
            let params = ops::ConvParams {
                strides: two(attr_ints(node, "strides"), 1)?,
                pads: four(attr_ints(node, "pads"))?,
                dilations: two(attr_ints(node, "dilations"), 1)?,
                group: usize::try_from(attr_i(node, "group", 1)).or_else(|_| err("convolution group"))?,
            };
            one(ops::conv(arg(&ins, 0)?, arg(&ins, 1)?, opt_arg(&ins, 2).map(|t| &**t), &params))
        }
        "ConvTranspose" => {
            if attr_i(node, "group", 1) != 1 || two(attr_ints(node, "dilations"), 1)? != [1, 1] {
                return err("ConvTranspose with groups or dilations is not supported");
            }
            one(ops::conv_transpose(
                arg(&ins, 0)?,
                arg(&ins, 1)?,
                opt_arg(&ins, 2).map(|t| &**t),
                two(attr_ints(node, "strides"), 1)?,
                four(attr_ints(node, "pads"))?,
                two(attr_ints(node, "output_padding"), 0)?,
            ))
        }
        "BatchNormalization" => {
            one(ops::batch_norm(arg(&ins, 0)?, arg(&ins, 1)?, arg(&ins, 2)?, arg(&ins, 3)?, arg(&ins, 4)?, attr_f(node, "epsilon", 1e-5)))
        }
        "Resize" => {
            let x = arg(&ins, 0)?;
            let (h, w) = (tensor_dim(x, 2)?, tensor_dim(x, 3)?);
            let scales = opt_arg(&ins, 2).filter(|t| !t.is_empty());
            let sizes = opt_arg(&ins, 3).filter(|t| !t.is_empty());
            let (out_hw, given) = match (scales, sizes) {
                (Some(s), _) => {
                    let s = s.as_f()?;
                    let [_, _, sh, sw] = s else { return err("Resize scales do not fit") };
                    ((((h as f32) * sh).floor().max(0.0) as usize, ((w as f32) * sw).floor().max(0.0) as usize), Some((*sh, *sw)))
                }
                (None, Some(sz)) => {
                    let v = sz.ints()?;
                    let [_, _, a, b] = v.as_slice() else { return err("Resize sizes do not fit") };
                    ((usize::try_from(*a).or_else(|_| err("Resize size"))?, usize::try_from(*b).or_else(|_| err("Resize size"))?), None)
                }
                _ => return err("Resize with neither scales nor sizes"),
            };
            one(ops::resize(x, out_hw, given, attr_s(node, "mode", "nearest"), attr_s(node, "coordinate_transformation_mode", "half_pixel")))
        }
        op => err(format!("operator {op} is not supported")),
    }
}

fn tensor_dim(t: &Tensor, i: usize) -> Result<usize> {
    t.shape.get(i).copied().map_or_else(|| err("tensor has too few dimensions"), Ok)
}

/// Whether a tensor holds floats (for callers that read outputs).
pub fn is_float(t: &Tensor) -> bool {
    matches!(t.data, Data::F(_))
}
