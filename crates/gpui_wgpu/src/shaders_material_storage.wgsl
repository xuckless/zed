// Backdrop materials over the storage-buffer transport (see `shaders_storage.wgsl`). The records are read as 16-byte
// texels: a 248-byte struct would break GLES devices without `BUFFER_BINDINGS_NOT_16_BYTE_ALIGNED`.

@group(1) @binding(0) var<storage, read> b_backdrop_texels: array<vec4<u32>>;

fn backdrop_texel(index: u32) -> vec4<u32> {
    return b_backdrop_texels[index];
}
