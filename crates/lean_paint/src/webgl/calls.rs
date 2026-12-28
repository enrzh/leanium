//! The calls of script by number. `prelude_webgl.js` of `lean_js` has the same list.

macro_rules! calls {
    ($($name:ident)*) => {
        /// A method of the context, or a step of one.
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Call { $($name),* }

        /// Their names, in order.
        pub const CALLS: &[&str] = &[$(stringify!($name)),*];

        impl Call {
            /// The call with this number.
            pub fn new(number: u32) -> Option<Call> {
                const ALL: &[Call] = &[$(Call::$name),*];
                ALL.get(number as usize).copied()
            }
        }
    };
}

calls! {
    fail getError resize sync lose create remove is
    activeTexture attachShader bindAttribLocation bindBuffer bindFramebuffer bindRenderbuffer bindTexture
    blendColor blendEquation blendFunc bufferData bufferSubData checkFramebufferStatus clear clearColor
    clearDepth clearStencil colorMask compileShader copyTexImage2D copyTexSubImage2D cullFace depthFunc depthMask
    depthRange detachShader enable drawArrays drawElements vertexAttribArray finish framebufferRenderbuffer
    framebufferTexture2D frontFace generateMipmap getActiveAttrib getActiveUniform getAttribLocation
    getBufferParameter getParameter getFramebufferAttachmentParameter getProgramParameter getProgramInfoLog
    getRenderbufferParameter getShaderParameter getShaderInfoLog getShaderSource getTexParameter getUniform
    getUniformLocation getVertexAttrib getVertexAttribOffset hint isEnabled lineWidth linkProgram pixelStorei
    polygonOffset readPixels renderbufferStorage sampleCoverage scissor shaderSource stencilFunc stencilMask
    stencilOp texImage2D texSubImage2D texParameter uniform useProgram validateProgram vertexAttrib
    vertexAttribPointer viewport getAttachedShaders
    extend texImage3D texSubImage3D texStorage compressedTexImage compressedTexSubImage copyTexSubImage3D
    copyBufferSubData getBufferSubData vertexAttribDivisor bindVertexArray bindSampler samplerParameter
    getSamplerParameter beginQuery endQuery getQuery getQueryParameter clientWaitSync getSyncParameter
    bindTransformFeedback beginTransformFeedback endTransformFeedback pauseTransformFeedback
    transformFeedbackVaryings getTransformFeedbackVarying bindBufferRange getIndexedParameter
    getUniformBlockIndex getUniformIndices getActiveUniforms getActiveUniformBlockParameter
    getActiveUniformBlockName uniformBlockBinding getFragDataLocation framebufferTextureLayer drawBuffers
    readBuffer blitFramebuffer clearBuffer getInternalformatParameter contextInfo isContextLost retained
}

macro_rules! extensions {
    ($($name:ident)*) => {
        /// What a page can ask for on top. The number is a bit in what it has.
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Extension { $($name),* }

        /// Their names, in order. `prelude_webgl.js` has the same list.
        pub const EXTENSIONS: &[&str] = &[$(stringify!($name)),*];
    };
}

extensions! {
    OES_standard_derivatives OES_element_index_uint OES_vertex_array_object ANGLE_instanced_arrays
    OES_texture_float OES_texture_float_linear OES_texture_half_float OES_texture_half_float_linear
    WEBGL_depth_texture WEBGL_draw_buffers EXT_blend_minmax EXT_frag_depth EXT_shader_texture_lod
    EXT_texture_filter_anisotropic EXT_color_buffer_float EXT_color_buffer_half_float WEBGL_color_buffer_float
    EXT_float_blend WEBGL_compressed_texture_s3tc WEBGL_compressed_texture_s3tc_srgb WEBGL_compressed_texture_etc
    WEBGL_compressed_texture_astc EXT_texture_compression_bptc EXT_texture_compression_rgtc WEBGL_lose_context
}
