// Backdrop materials over the texture transport (see `shaders_webgl.wgsl`).

fn backdrop_texel(index: u32) -> vec4<u32> {
    return fetch_instance_texel(index, textureDimensions(t_instances).x);
}
