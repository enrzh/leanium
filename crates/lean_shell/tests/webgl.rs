//! WebGL in captured pages, from a local HTTP server on 127.0.0.1. What it is
//! without `allow` is in `webgl_off.rs`. Where there is no graphics processor,
//! `getContext('webgl')` is null and nothing else is tested.

use std::io::{Read, Write};
use std::net::TcpListener;

use lean_paint::{Color, FontContext, Pixmap};
use lean_shell::{capture, default_renderer, style, CaptureOptions, LoadOptions, PageLoader, Viewport};

/// Serves one page to all who ask.
fn serve(html: String) -> String {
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
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", html.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(html.as_bytes());
        }
    });
    origin
}

/// Runs a script with a context `g` of the canvas `c`, and helpers. Returns the text that it says, and the picture.
fn shot(options: &str, script: &str) -> Option<(String, Pixmap)> {
    lean_paint::webgl::allow();
    let html = format!(
        "<!doctype html><style>body{{margin:0;background:#00f}}canvas{{display:block}}</style><canvas id=c width=40 height=40></canvas><p></p><script>
         const say = (...v) => {{ document.querySelector('p').textContent += v.join() + ';'; }};
         const g = c.getContext('webgl', {options});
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
    let page = PageLoader::new().load(&serve(html), &LoadOptions { viewport, ..LoadOptions::default() }).unwrap();
    let mut fonts = FontContext::new();
    let mut styles = style(&page, viewport);
    let opts = CaptureOptions { viewport, full_page: false, background: Color::WHITE };
    let c = capture(&page, &mut styles, default_renderer(), &mut fonts, &opts).unwrap();
    let doc = &page.document;
    let p = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p")).unwrap();
    let text = doc.text_content(p);
    if text == "none;" {
        // On a machine that only builds there may be no graphics processor.
        eprintln!("there is no graphics processor: nothing was tested");
        return None;
    }
    Some((text, Pixmap::decode_png(&c.png).unwrap()))
}

fn color(p: &Pixmap, x: u32, y: u32) -> (u8, u8, u8) {
    let p = p.pixel(x, y).unwrap();
    (p.red(), p.green(), p.blue())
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

/// The prelude and the engine count the calls in the same way.
#[test]
fn calls_have_the_same_numbers() {
    let text = include_str!("../../lean_js/src/prelude_webgl.js").replace("'\n      + '", "");
    assert!(text.contains(&format!("('{}').split(' ')", lean_paint::webgl::CALLS.join(" "))));
}
