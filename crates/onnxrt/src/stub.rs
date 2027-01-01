//! A build without ONNX Runtime (no `ort` feature, the web or Android): everything is unavailable.

use std::path::Path;

use crate::{Elem, Error, Input, Provider, Runtime, Tensor, Want};

fn why() -> Error {
    Error::Unavailable("this build does not include ONNX Runtime".into())
}

pub(crate) fn runtime() -> Result<&'static Runtime, Error> {
    Err(why())
}

pub(crate) fn peek() -> Option<Result<&'static Runtime, Error>> {
    Some(Err(why()))
}

/// No library is ever in this process: there is none to load.
pub(crate) fn library_in_use() -> bool {
    false
}

/// No library is ever in this process: none came from a path the user chose.
pub(crate) fn loaded_from_override() -> bool {
    false
}

pub(crate) struct Session;

type LoadedSession = (Session, Provider, Vec<String>, Vec<String>, Vec<(Elem, Vec<i64>)>, bool);

#[allow(dead_code)] // the variants are built only where ONNX Runtime is compiled in
pub(crate) enum Source<'a> {
    Bytes(&'a [u8]),
    File(&'a Path),
}

pub(crate) fn load(_: &Runtime, _: Source<'_>, _: Want, _: &[usize]) -> Result<LoadedSession, Error> {
    Err(why())
}

pub(crate) fn run(_: &Session, _: &[String], _: &[Elem], _: &[Input]) -> Result<Vec<Tensor>, Error> {
    Err(why())
}

#[cfg(test)]
pub(crate) fn parse_version(_: &str) -> Option<String> {
    None
}
