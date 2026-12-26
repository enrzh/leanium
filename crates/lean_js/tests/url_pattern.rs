//! `URLPattern`.

mod common;

use common::{check, page};

#[test]
fn patterns_match_parts_of_urls() {
    let (mut js, _) = page("");
    let show = |source: &str| format!("(() => {{ try {{ return {source} }} catch (e) {{ return e.name }} }})()");
    let parts = |arguments: &str| show(&format!("((p) => [p.protocol, p.hostname, p.port, p.pathname, p.search, p.hash].join(' '))(new URLPattern({arguments}))"));
    let groups = |arguments: &str, part: &str, url: &str| show(&format!("JSON.stringify(new URLPattern({arguments}).exec('{url}')?.{part}.groups)"));
    let cases = [
        (parts("'/books/:id', 'https://example.com'"), "https example.com  /books/:id * *"),
        (parts("{ pathname: '/books/:id(\\\\d+)' }"), "* * * /books/:id(\\d+) * *"),
        (parts("'http{s}?://*.a.test:8080/x?q=*#h'"), "http{s}? *.a.test 8080 /x q=* h"),
        (parts("'data\\\\:foo*'"), "data   foo* * *"),
        (parts("{ pathname: './z', baseURL: 'https://q.test/a/b?c#d' }"), "https q.test  /a/z * *"),
        (parts("{ protocol: 'https', port: '443' }"), "https *  * * *"),
        // Without the backslashes the colons begin names, and `:` is none.
        (parts("'https://[\\\\:\\\\:1]:3000/'"), "https [\\:\\:1] 3000 / * *"),
        (parts("'https://[::1]:3000/'"), "TypeError"),
        (parts("{ pathname: '/caf\u{e9}/{:a}b' }"), "* * * /caf%C3%A9/{:a}b * *"),
        (parts("'nope'"), "TypeError"),
        (parts("{ pathname: '/:a/:a' }"), "TypeError"),
        (parts("{ pathname: '/(' }"), "TypeError"),
        (groups("{ pathname: '/a/:b?/:c+' }", "pathname", "https://x.test/a/b/c/d"), r#"{"b":"b","c":"c/d"}"#),
        (groups("{ pathname: '/:a.:b' }", "pathname", "https://x.test/f.png"), r#"{"a":"f","b":"png"}"#),
        (groups("'https://*.x.test/*'", "hostname", "https://a.b.x.test/"), r#"{"0":"a.b"}"#),
        (show("new URLPattern({ pathname: '/FOO' }, { ignoreCase: true }).test('https://x.test/foo')"), "true"),
        (show("new URLPattern({ pathname: '/FOO' }).test('https://x.test/foo')"), "false"),
        (show("new URLPattern({ pathname: '/a/*' }).test({ pathname: '/a/b' })"), "true"),
        (show("new URLPattern('/a', 'https://x.test').test('no URL')"), "false"),
        (show("new URLPattern({ pathname: '/(a|b)' }).hasRegExpGroups"), "true"),
    ];
    check(&mut js, &cases.iter().map(|(source, want)| (source.as_str(), *want)).collect::<Vec<_>>());
}
