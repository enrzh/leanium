//! WebGL is off as long as nobody has turned it on. In a file of its own, as `allow` counts for the whole process.

use std::io::{Read, Write};
use std::net::TcpListener;

use lean_shell::{LoadOptions, PageLoader};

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

#[test]
fn there_is_no_webgl_by_default() {
    let html = "<!doctype html><canvas id=c></canvas><p></p><script>
        const f = document.createElement('iframe'); document.body.append(f);
        document.querySelector('p').textContent = [c.getContext('webgl') === null, c.getContext('experimental-webgl') === null, typeof WebGLRenderingContext,
          typeof f.contentWindow.WebGLRenderingContext, c.getContext('2d') !== null].join();
        </script>";
    let page = PageLoader::new().load(&serve(html.into()), &LoadOptions::default()).unwrap();
    let doc = &page.document;
    let p = doc.descendants(doc.root()).find(|&n| doc.tag_name(n) == Some("p")).unwrap();
    assert_eq!(doc.text_content(p), "true,true,undefined,undefined,true");
    assert!(!lean_shell::has_webgl() && lean_gpu::process().is_none());
}
