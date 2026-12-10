//! `create_buffer_init` panics on invalid buffers (OOM/lost device, #1029); `Queue::write_buffer` reports them as device errors instead.

/// Creates a `COPY_DST` buffer with `contents` zero-padded to a non-zero 4-byte multiple.
pub(crate) fn buffer_init(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: Option<&str>,
    contents: &[u8],
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    let padded = padded(contents);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label,
        size: padded.len() as u64,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, &padded);
    buffer
}

fn padded(contents: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let align = wgpu::COPY_BUFFER_ALIGNMENT as usize;
    let len = contents.len().max(1).div_ceil(align).saturating_mul(align);
    if len == contents.len() {
        return std::borrow::Cow::Borrowed(contents);
    }
    let mut v = contents.to_vec();
    v.resize(len, 0);
    std::borrow::Cow::Owned(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_is_aligned_and_keeps_the_contents() {
        for n in 0..12usize {
            let data: Vec<u8> = (1..=n as u8).collect();
            let p = padded(&data);
            assert!(!p.is_empty() && p.len().is_multiple_of(4), "{n} bytes → {}", p.len());
            assert_eq!(&p[..n], &data[..]);
            assert!(p[n..].iter().all(|b| *b == 0));
        }
    }
}
