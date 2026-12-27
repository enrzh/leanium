//! WebGL in captured pages, from a local HTTP server on 127.0.0.1. What it is
//! without `allow_webgl` is in `webgl_off.rs`. Needs `leanium-gpu` (`cargo build -p lean_gpu`). Where there is no graphics processor,
//! `getContext('webgl')` is null and nothing else is tested.

use std::io::{Read, Write};
use std::net::TcpListener;

use lean_paint::{Color, FontContext, Pixmap};
use lean_shell::{capture, default_renderer, style, CaptureOptions, LoadOptions, PageLoader, Viewport};

/// Serves one resource to all who ask.
fn serve(headers: &'static str, body: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let head = format!("HTTP/1.1 200 OK\r\n{headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    origin
}

/// Runs a script with a context `g` of the canvas `c`, and helpers. Returns the text that it says, and the picture.
fn shot(options: &str, script: &str) -> Option<(String, Pixmap)> {
    shot_of("webgl", options, script)
}

fn shot_of(kind: &str, options: &str, script: &str) -> Option<(String, Pixmap)> {
    lean_shell::allow_webgl();
    let html = format!(
        "<!doctype html><style>body{{margin:0;background:#00f}}canvas{{display:block}}</style><canvas id=c width=40 height=40></canvas><p></p><script>
         const say = (...v) => {{ document.querySelector('p').textContent += v.join() + ';'; }};
         const g = c.getContext('{kind}', {options});
         const shader = (type, text) => {{ const s = g.createShader(type); g.shaderSource(s, text); g.compileShader(s); return s; }};
         const program = (v, f) => {{ const p = g.createProgram(); g.attachShader(p, shader(g.VERTEX_SHADER, v)); g.attachShader(p, shader(g.FRAGMENT_SHADER, f)); g.linkProgram(p);
           if (!g.getProgramParameter(p, g.LINK_STATUS)) say(g.getProgramInfoLog(p)); g.useProgram(p); return p; }};
         const points = (...v) => {{ g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer()); g.bufferData(g.ARRAY_BUFFER, new Float32Array(v), g.STATIC_DRAW);
           g.enableVertexAttribArray(0); g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0); }};
         const at = (x, y) => {{ const p = new Uint8Array(4); g.readPixels(x, y, 1, 1, g.RGBA, g.UNSIGNED_BYTE, p); return p; }};
         const V = 'attribute vec2 at; void main() {{ gl_Position = vec4(at, 0.0, 1.0); }}';
         const F = 'precision mediump float; uniform vec4 color; void main() {{ gl_FragColor = color; }}';
         if (g === null) say('none'); else {{ {script} }}
         </script>"
    );
    let viewport = Viewport { width: 100.0, height: 100.0, device_pixel_ratio: 1.0 };
    let url = serve("Content-Type: text/html", html.into_bytes());
    let page = PageLoader::new().load(&url, &LoadOptions { viewport, ..LoadOptions::default() }).unwrap();
    let mut fonts = FontContext::new();
    let mut styles = style(&page, viewport);
    let opts = CaptureOptions { viewport, full_page: false, background: Color::WHITE };
    let c = capture(&page, &mut styles, default_renderer(), &mut fonts, &opts).unwrap();
    let doc = &page.document;
    let p = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p")).unwrap();
    let text = doc.text_content(p);
    if text == "none;" {
        assert!(!lean_shell::has_webgl(), "a context was expected: is `leanium-gpu` built?");
        return None;
    }
    Some((text, Pixmap::decode_png(&c.png).unwrap()))
}

fn color(p: &Pixmap, x: u32, y: u32) -> (u8, u8, u8) {
    let p = p.pixel(x, y).unwrap();
    (p.red(), p.green(), p.blue())
}

#[test]
fn webgl_attributes_extensions_and_waits() {
    let script = "say(g.getContextAttributes().failIfMajorPerformanceCaveat);
        say(g.getParameter(0x9245) === null, g.getError() === g.INVALID_ENUM);
        const x = g.getExtension('WEBGL_debug_renderer_info');
        say(g.getSupportedExtensions().includes('WEBGL_debug_renderer_info'), g.getParameter(x.UNMASKED_VENDOR_WEBGL), g.getParameter(x.UNMASKED_RENDERER_WEBGL));
        const f = g.fenceSync(g.SYNC_GPU_COMMANDS_COMPLETE, 0);
        g.waitSync(f, 0, g.TIMEOUT_IGNORED); say(g.getError());
        g.waitSync(f, 0, 1); say(g.getError() === g.INVALID_VALUE);
        say(g.clientWaitSync(f, 0, 1) === g.WAIT_FAILED, g.getError() === g.INVALID_OPERATION);
        c.width = 1620; c.height = 1620; say(g.getContextAttributes().antialias, g.getParameter(g.SAMPLE_BUFFERS));
        c.width = 40; c.height = 40; say(g.getContextAttributes().antialias, g.getError());";
    let Some((text, _)) = shot_of("webgl2", "{failIfMajorPerformanceCaveat:true}", script) else { return };
    assert_eq!(text, "true;true,true;true,Apple Inc.,Apple GPU (Metal);0;true;true,true;false,0;true,0;");
}

#[test]
fn a_triangle_is_in_the_page() {
    let script = "const p = program(V, F); points(-1, -1, 1, -1, -1, 1); g.uniform4f(g.getUniformLocation(p, 'color'), 1, 0, 0, 1);
        g.drawArrays(g.TRIANGLES, 0, 3); say(at(5, 5)); say(at(35, 35)); say(g.getError());
        const d = document.createElement('canvas'); const x = d.getContext('2d'); x.drawImage(c, 0, 0); say(x.getImageData(5, 34, 1, 1).data);";
    let Some((text, picture)) = shot("{}", script) else { return };
    assert_eq!(text, "255,0,0,255;0,0,0,0;0;255,0,0,255;");
    // The lower left half is red, and the page is seen through the rest.
    assert_eq!(color(&picture, 5, 34), (255, 0, 0));
    assert_eq!(color(&picture, 35, 5), (0, 0, 255));
}

#[test]
fn alpha_is_as_the_page_wants_it() {
    let clear = "g.clearColor(0, 0.5, 0, 0.5); g.clear(g.COLOR_BUFFER_BIT);";
    let Some((_, picture)) = shot("{}", clear) else { return };
    let (r, green, b) = color(&picture, 20, 20);
    assert!(r == 0 && green.abs_diff(128) <= 1 && b.abs_diff(127) <= 1, "{r} {green} {b}");
    let (_, picture) = shot("{ alpha: false }", clear).unwrap();
    assert!(color(&picture, 20, 20).1.abs_diff(128) <= 1 && color(&picture, 20, 20).2 == 0);
}

#[test]
fn mistakes_are_told() {
    let script = "const s = shader(g.FRAGMENT_SHADER, 'void main() { nothing }'); say(g.getShaderParameter(s, g.COMPILE_STATUS), g.getShaderInfoLog(s).startsWith('ERROR: 0:1'));
        program(V, F); points(-1, -1, 1, -1, -1, 1);
        g.bindBuffer(g.ELEMENT_ARRAY_BUFFER, g.createBuffer()); g.bufferData(g.ELEMENT_ARRAY_BUFFER, new Uint16Array([0, 1, 9]), g.STATIC_DRAW);
        say(g.getError()); g.drawElements(g.TRIANGLES, 3, g.UNSIGNED_SHORT, 0); say(g.getError() === g.INVALID_OPERATION);
        g.drawElements(g.TRIANGLES, 30, g.UNSIGNED_SHORT, 0); say(g.getError() === g.INVALID_OPERATION, g.getError());";
    let Some((text, _)) = shot("{}", script) else { return };
    assert_eq!(text, "false,true;0;true;true,0;");
}

#[test]
fn textures_come_from_nothing_and_from_canvases() {
    let script = "const t = g.createTexture(); g.bindTexture(g.TEXTURE_2D, t); g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, 16, 16, 0, g.RGBA, g.UNSIGNED_BYTE, null);
        g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer()); g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, t, 0);
        say(g.checkFramebufferStatus(g.FRAMEBUFFER) === g.FRAMEBUFFER_COMPLETE, at(3, 3));
        const d = document.createElement('canvas'); d.width = d.height = 16; const x = d.getContext('2d'); x.fillStyle = 'rgb(10, 20, 30)'; x.fillRect(0, 0, 16, 8);
        g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, d); say(at(3, 3)); say(at(3, 12));
        g.pixelStorei(g.UNPACK_FLIP_Y_WEBGL, true); g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, d); say(at(3, 12)); say(g.getError());";
    let Some((text, _)) = shot("{}", script) else { return };
    assert_eq!(text, "true,0,0,0,0;10,20,30,255;0,0,0,0;10,20,30,255;0;");
}

/// What large libraries do for each picture: blocks, vertex arrays, instances, a picture with many samples that is brought together, and a
/// pass over it.
#[test]
fn a_scene_of_the_newer_version() {
    let script = "const H = '#version 300 es\\nprecision highp float; precision highp int;\\n';
        const scene = program(H + `layout(std140) uniform Camera { mat4 view; vec4 tint; }; layout(location = 0) in vec2 at; layout(location = 1) in float move;
            flat out int n; void main() { n = gl_InstanceID; gl_Position = view * vec4(at + vec2(move, 0.0), 0.0, 1.0); }`,
          H + `layout(std140) uniform Camera { mat4 view; vec4 tint; }; flat in int n; layout(location = 0) out vec4 a; layout(location = 1) out vec4 b;
            void main() { a = n == 0 ? tint : vec4(0.0, 0.0, 1.0, 1.0); b = vec4(1.0); }`);
        const over = program(H + 'out vec2 uv; void main() { uv = vec2(gl_VertexID == 1 ? 2.0 : 0.0, gl_VertexID == 2 ? 2.0 : 0.0); gl_Position = vec4(uv * 2.0 - 1.0, 0.0, 1.0); }',
          H + 'uniform highp sampler2DArray maps; in vec2 uv; out vec4 c; void main() { c = texture(maps, vec3(uv, 1.0)); }');
        const block = g.createBuffer(); g.bindBufferBase(g.UNIFORM_BUFFER, 2, block);
        g.bufferData(g.UNIFORM_BUFFER, new Float32Array([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 0.5, 0, 1]), g.DYNAMIC_DRAW);
        g.uniformBlockBinding(scene, g.getUniformBlockIndex(scene, 'Camera'), 2);
        const array = g.createVertexArray(); g.bindVertexArray(array);
        points(-1, -1, 0, -1, -1, 1, 0, -1, -1, 1, 0, 1);
        g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer()); g.bufferData(g.ARRAY_BUFFER, new Uint8Array([0, 1]), g.STATIC_DRAW);
        g.enableVertexAttribArray(1); g.vertexAttribPointer(1, 1, g.UNSIGNED_BYTE, false, 0, 0); g.vertexAttribDivisor(1, 1); g.bindVertexArray(null);
        const maps = g.createTexture(); g.bindTexture(g.TEXTURE_2D_ARRAY, maps); g.texStorage3D(g.TEXTURE_2D_ARRAY, 1, g.RGBA8, 40, 40, 2);
        g.texParameteri(g.TEXTURE_2D_ARRAY, g.TEXTURE_MIN_FILTER, g.LINEAR);
        const many = g.createFramebuffer(), one = g.createFramebuffer(); g.bindFramebuffer(g.FRAMEBUFFER, many);
        for (const i of [0, 1]) { g.bindRenderbuffer(g.RENDERBUFFER, g.createRenderbuffer()); g.renderbufferStorageMultisample(g.RENDERBUFFER, 4, g.RGBA8, 40, 40);
          g.framebufferRenderbuffer(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0 + i, g.RENDERBUFFER, g.getParameter(g.RENDERBUFFER_BINDING)); }
        g.drawBuffers([g.COLOR_ATTACHMENT0, g.COLOR_ATTACHMENT1]); say(g.checkFramebufferStatus(g.FRAMEBUFFER) === g.FRAMEBUFFER_COMPLETE);
        g.clearBufferfv(g.COLOR, 0, [0, 0, 0, 0]); g.useProgram(scene); g.bindVertexArray(array); g.drawArraysInstanced(g.TRIANGLES, 0, 6, 2); g.bindVertexArray(null);
        g.bindFramebuffer(g.FRAMEBUFFER, one); g.framebufferTextureLayer(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, maps, 0, 1);
        g.bindFramebuffer(g.READ_FRAMEBUFFER, many); g.blitFramebuffer(0, 0, 40, 40, 0, 0, 40, 40, g.COLOR_BUFFER_BIT, g.NEAREST);
        g.bindFramebuffer(g.FRAMEBUFFER, null); g.useProgram(over); g.drawArrays(g.TRIANGLES, 0, 3); say(g.getError());
        g.bindBuffer(g.PIXEL_PACK_BUFFER, g.createBuffer()); g.bufferData(g.PIXEL_PACK_BUFFER, 4, g.STREAM_READ);
        g.readPixels(5, 5, 1, 1, g.RGBA, g.UNSIGNED_BYTE, 0); const got = new Uint8Array(6); g.getBufferSubData(g.PIXEL_PACK_BUFFER, 0, got, 1, 4); say(got);
        g.bindBuffer(g.PIXEL_PACK_BUFFER, null); say(at(35, 35)); say(g.getError(), g.getParameter(g.MAX_SAMPLES), g.getContextAttributes().antialias);";
    let Some((text, picture)) = shot_of("webgl2", "{}", script) else { return };
    assert_eq!(text, "true;0;0,255,128,0,255,0;0,0,255,255;0,4,true;");
    assert_eq!((color(&picture, 5, 5), color(&picture, 35, 35)), ((255, 128, 0), (0, 0, 255)));
}

/// The prelude and the engine count the calls in the same way.
#[test]
fn calls_have_the_same_numbers() {
    let text = include_str!("../../lean_js/src/prelude_webgl.js").replace("'\n      + '", "");
    assert!(text.contains(&format!("('{}').split(' ')", lean_paint::webgl::CALLS.join(" "))));
    assert!(text.contains(&format!("('{}'", lean_paint::webgl::EXTENSIONS.join(" "))));
}

/// Frames that are taken away, shown elsewhere and written to files.
#[test]
fn a_canvas_without_an_element_gives_its_pictures() {
    let script = "const f = new OffscreenCanvas(40, 40), o = f.getContext('webgl2', { preserveDrawingBuffer: true, antialias: false }), s = document.createElement('canvas');
        document.body.prepend(s); s.width = s.height = 40; s.style.display = 'block';
        const r = s.getContext('bitmaprenderer'), x = document.createElement('canvas').getContext('2d');
        const pixel = (from) => { x.clearRect(0, 0, 99, 99); x.drawImage(from, 0, 0); return x.getImageData(2, 2, 1, 1).data; };
        o.clearColor(1, 0, 0, 1); o.clear(o.COLOR_BUFFER_BIT); const first = f.transferToImageBitmap(); say(first.width, pixel(first)); say(pixel(f));
        o.enable(o.SCISSOR_TEST); o.scissor(0, 0, 9, 9); o.clearColor(0, 1, 0, 1); o.clear(o.COLOR_BUFFER_BIT); say(pixel(f));
        r.transferFromImageBitmap(first); say(first.width, pixel(s)); f.width = 20; say(o.drawingBufferWidth, o.getError(), pixel(f));
        const u = document.createElement('canvas').getContext('webgl'); u.clearColor(0, 0, 0.5, 0.5); u.clear(u.COLOR_BUFFER_BIT); const url = u.canvas.toDataURL();
        say(url.startsWith('data:image/png;base64,') && url.length > 100, pixel(u.canvas));";
    let Some((text, picture)) = shot("{}", script) else { return };
    assert_eq!(text, "40,255,0,0,255;0,0,0,0;0,0,0,0;0,255,0,0,255;20,0,0,0,0,0;true,0,0,255,128;");
    assert_eq!(color(&picture, 5, 34), (255, 0, 0));
}

/// A worker draws for a `<canvas>` and makes pictures, with both kinds of context.
#[test]
fn a_worker_draws_for_the_page() {
    let script = r#"const source = `onmessage = ({ data, ports }) => {
          const { canvas, bitmap } = data, seen = [ports.length, canvas.width, typeof document, typeof HTMLCanvasElement, bitmap.width];
          const o = canvas.getContext('webgl2'); let n = 0;
          const flat = new OffscreenCanvas(8, 8), x = flat.getContext('2d'); x.drawImage(bitmap, 0, 0); seen.push(x.getImageData(1, 1, 1, 1).data.join('.'));
          x.fillStyle = 'lime'; x.fillRect(0, 0, 8, 8); seen.push(x.measureText('word').width > 5);
          const frame = (time) => {
            o.clearColor(n / 3, 0, 0, 1); o.clear(o.COLOR_BUFFER_BIT); n++;
            if (n < 4) return requestAnimationFrame(frame);
            canvas.width = 20; o.clearColor(1, 1, 0, 1); o.clear(o.COLOR_BUFFER_BIT);
            const made = flat.transferToImageBitmap();
            setTimeout(() => requestAnimationFrame(() => postMessage({ seen: [...seen, o.getError(), time > 0].join(), made }, [made])), 50);
          };
          requestAnimationFrame(frame);
        }`;
        const shown = document.createElement('canvas'); shown.width = shown.height = 40; shown.style.cssText = 'display:block;width:40px;height:40px'; document.body.prepend(shown);
        const away = shown.transferControlToOffscreen();
        const errors = [() => shown.getContext('2d'), () => shown.transferControlToOffscreen()].map((f) => { try { f(); } catch (e) { return e.name; } });
        const small = document.createElement('canvas'); small.width = small.height = 4; small.getContext('2d').fillRect(0, 0, 4, 4);
        const w = new Worker(URL.createObjectURL(new Blob([source])));
        createImageBitmap(small).then((bitmap) => {
          w.postMessage({ canvas: away, bitmap }, [away, bitmap]);
          try { away.getContext('2d'); } catch (e) { errors.push(e.name); }
          say(away.width, bitmap.width, ...errors);
        });
        w.onerror = (e) => say(e.message);
        w.onmessage = ({ data: { seen, made } }) => { const x = small.getContext('2d'); x.drawImage(made, 0, 0); say(seen, shown.width, x.getImageData(1, 1, 1, 1).data.join('.')); };"#;
    let Some((text, picture)) = shot("{}", script) else { return };
    assert_eq!(text, "0,0,InvalidStateError,InvalidStateError,InvalidStateError;0,40,undefined,undefined,4,0.0.0.255,true,0,true,20,0.255.0.255;");
    assert_eq!(color(&picture, 5, 34), (255, 255, 0));
}

/// An `OffscreenCanvas` that stays with the page shows what it has at the end of a task.
#[test]
fn a_canvas_can_be_drawn_on_from_the_same_page() {
    let script = "const s = document.createElement('canvas'); s.width = s.height = 40; s.style.display = 'block'; document.body.prepend(s);
        const x = structuredClone(s.transferControlToOffscreen === undefined ? 0 : { a: 1 }).a; const o = s.transferControlToOffscreen(), t = structuredClone(o, { transfer: [o] });
        const p = t.getContext('2d'); p.fillStyle = 'red'; p.fillRect(0, 0, 40, 40); say(x, t instanceof OffscreenCanvas, o.width, t.width);";
    let Some((text, picture)) = shot("{}", script) else { return };
    assert_eq!(text, "1,true,0,40;");
    assert_eq!(color(&picture, 5, 34), (255, 0, 0));
}

#[test]
fn texture_uploads_require_a_readable_picture() {
    let mut image = Pixmap::new(2, 2).unwrap();
    for pixel in image.data_mut().chunks_exact_mut(4) {
        pixel.copy_from_slice(&[200, 30, 10, 255]);
    }
    // Same response in both cases. The header alone cannot make a no-CORS load readable.
    let url = serve("Content-Type: image/png\r\nAccess-Control-Allow-Origin: *", lean_paint::encode_png(&image));
    let script = r#"
        const i = new Image(), target = g.TEXTURE_2D, rgba = g.RGBA, byte = g.UNSIGNED_BYTE;
        const t = g.createTexture();
        g.bindTexture(target, t);
        g.texImage2D(target, 0, rgba, 2, 2, 0, rgba, byte, null);
        g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer());
        g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, target, t, 0);
        const attempt = f => { try { f(); return 'ok'; } catch (e) { return e.name; } };
        const upload = source => say(
            attempt(() => g.texImage2D(target, 0, rgba, rgba, byte, source)),
            attempt(() => g.texSubImage2D(target, 0, 0, 0, rgba, byte, source)),
            at(0, 0), g.getError());
        i.onload = async () => {
            upload(i);
            const flat = new OffscreenCanvas(2, 2);
            flat.getContext('2d').drawImage(i, 0, 0);
            upload(flat);
            const bitmap = await createImageBitmap(flat);
            upload(bitmap);
            const w = new Worker(URL.createObjectURL(new Blob(['onmessage = () => {}'])));
            say(attempt(() => w.postMessage(bitmap)), attempt(() => w.postMessage(bitmap, [bitmap])), bitmap.width);
            w.terminate();
        };
        ATTRIBUTE
        i.src = 'PICTURE';
    "#;
    for (attribute, result, worker) in [
        ("", "SecurityError,SecurityError,0,0,0,0,0;", "SecurityError,SecurityError,2;"),
        ("i.crossOrigin = 'anonymous';", "ok,ok,200,30,10,255,0;", "ok,ok,0;"),
    ] {
        let source = script.replace("ATTRIBUTE", attribute).replace("PICTURE", &url);
        let Some((text, _)) = shot("{}", &source) else { return };
        assert_eq!(text, result.repeat(3) + worker);
    }
}

#[test]
fn fresh_and_replaced_storage_reads_as_zero() {
    let script = r#"
        const bytes = new Uint8Array(64), target = g.ARRAY_BUFFER;
        const check = () => say(bytes.every(b => b === 0), g.getError());
        const read = () => {
            bytes.fill(123);
            g.readPixels(0, 0, 4, 4, g.RGBA, g.UNSIGNED_BYTE, bytes);
            check();
        };
        read();
        g.clearColor(1, 0, 0, 1);
        g.clear(g.COLOR_BUFFER_BIT);
        say(at(0, 0));
        c.width = 40;
        read();
        for (let i = 0; i < 2; i++) {
            const b = g.createBuffer();
            g.bindBuffer(target, b);
            for (let j = 0; j < 2; j++) {
                g.bufferData(target, bytes.length, g.STATIC_DRAW);
                bytes.fill(123);
                g.getBufferSubData(target, 0, bytes);
                check();
                g.bufferSubData(target, 0, bytes.fill(255));
            }
            g.deleteBuffer(b);
        }
        const t = g.createTexture();
        g.bindTexture(g.TEXTURE_2D, t);
        g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer());
        g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, 4, 4, 0, g.RGBA, g.UNSIGNED_BYTE, bytes.fill(255));
        g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, t, 0);
        say(at(0, 0));
        g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, 4, 4, 0, g.RGBA, g.UNSIGNED_BYTE, null);
        read();
        const r = g.createRenderbuffer();
        g.bindRenderbuffer(g.RENDERBUFFER, r);
        g.renderbufferStorage(g.RENDERBUFFER, g.RGBA8, 4, 4);
        g.framebufferRenderbuffer(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.RENDERBUFFER, r);
        read();
        g.clear(g.COLOR_BUFFER_BIT);
        say(at(0, 0));
        g.renderbufferStorage(g.RENDERBUFFER, g.RGBA8, 4, 4);
        read();
    "#;
    let Some((text, _)) = shot_of("webgl2", "{preserveDrawingBuffer:true}", script) else { return };
    assert_eq!(text, format!("true,0;255,0,0,255;{}255,255,255,255;true,0;true,0;255,0,0,255;true,0;", "true,0;".repeat(5)));
}

#[test]
fn transfer_takes_the_pixels_before_the_first_paint() {
    let script = r#"
        for (const preserveDrawingBuffer of [false, true]) {
            const f = new OffscreenCanvas(4, 4), o = f.getContext('webgl', {preserveDrawingBuffer});
            o.clearColor(1, 0, 0, 1);
            o.clear(o.COLOR_BUFFER_BIT);
            const first = f.transferToImageBitmap();
            const p = new Uint8Array(4).fill(123);
            o.readPixels(0, 0, 1, 1, o.RGBA, o.UNSIGNED_BYTE, p);
            const x = new OffscreenCanvas(4, 4).getContext('2d');
            x.drawImage(first, 0, 0);
            say(x.getImageData(0, 0, 1, 1).data, p, o.getError(), o.isContextLost());
        }
    "#;
    let Some((text, _)) = shot("{}", script) else { return };
    assert_eq!(text, "255,0,0,255,0,0,0,0,0,false;".repeat(2));
}
