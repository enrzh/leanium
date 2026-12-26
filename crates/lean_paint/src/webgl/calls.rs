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
}
