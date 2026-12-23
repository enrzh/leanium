//! Runs the html5lib test suites on the parser. The data in `html5lib/` comes
//! from <https://github.com/html5lib/html5lib-tests> (MIT, see the `LICENSE`
//! there): `tokenizer` as of c5495c5, `tree-construction` as of 9329e64, the
//! last commit that has it. Parse errors are not compared, as the parser does
//! not report any.
//!
//! `HTML5LIB_VERBOSE=1 cargo test -p lean_dom --test html5lib -- --nocapture`
//! prints what differs.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use lean_dom::{
    parse_html_limited, tokenize_for_tests, Atom, Document, HtmlParser, Namespace, NodeId, NodeKind, ParseLimits,
    ParseOptions, TestToken,
};

fn data(dir: &str, extension: &str) -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib").join(dir);
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == extension))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(&p).unwrap())
        })
        .collect()
}

fn verbose() -> bool {
    std::env::var_os("HTML5LIB_VERBOSE").is_some()
}

// ----- tree construction -----

#[derive(Debug, Default)]
struct TreeTest {
    data: String,
    context: Option<String>,
    script: Option<bool>,
    tree: String,
}

/// Splits a `.dat` file. Sections start with a line `#name`; a test starts
/// with `#data`.
fn tree_tests(file: &str) -> Vec<TreeTest> {
    let mut tests: Vec<TreeTest> = Vec::new();
    let mut section = "";
    for line in file.split('\n') {
        match line {
            "#data" => {
                tests.push(TreeTest::default());
                section = line;
                continue;
            }
            "#errors" | "#new-errors" | "#document-fragment" | "#document" => {
                section = line;
                continue;
            }
            "#script-on" | "#script-off" => {
                tests.last_mut().unwrap().script = Some(line == "#script-on");
                continue;
            }
            _ => {}
        }
        let Some(test) = tests.last_mut() else { continue };
        match section {
            "#data" => {
                test.data.push_str(line);
                test.data.push('\n');
            }
            "#document-fragment" => test.context = Some(line.to_owned()),
            "#document" => {
                test.tree.push_str(line);
                test.tree.push('\n');
            }
            _ => {}
        }
    }
    for t in &mut tests {
        t.data.pop();
        t.tree.truncate(t.tree.trim_end_matches('\n').len());
        t.tree.push('\n');
    }
    tests
}

/// Results that the standard has changed since the files were taken: `<?a b>`
/// is a processing instruction now, and unfinished ones are dropped. (File,
/// number, old and new part of the result.)
const CHANGED: [(&str, usize, &str, &str); 4] = [
    ("tests1.dat", 39, "| <!-- ? -->\n", ""),
    ("tests1.dat", 43, "<!-- ?COMMENT? -->", "<?COMMENT >"),
    ("tests1.dat", 46, "<!-- ?COM--MENT? -->", "<?COM--MENT >"),
    (
        "html5test-com.dat",
        11,
        "<!-- ?import namespace=\"foo\" implementation=\"#bar\" -->",
        "<?import namespace=\"foo\" implementation=\"#bar\">",
    ),
];

fn dump(doc: &Document, nodes: &[NodeId], depth: usize, out: &mut String) {
    for &n in nodes {
        let pad = "  ".repeat(depth);
        match doc.kind(n).unwrap() {
            NodeKind::Element => {
                let prefix = match doc.namespace(n).unwrap() {
                    Namespace::Svg => "svg ",
                    Namespace::MathMl => "math ",
                    _ => "",
                };
                writeln!(out, "| {pad}<{prefix}{}>", doc.tag_name(n).unwrap()).unwrap();
                let mut attrs: Vec<(Vec<u16>, String)> = doc
                    .attrs(n)
                    .map(|a| {
                        let prefix = match a.namespace {
                            Namespace::XLink => "xlink ",
                            Namespace::Xml => "xml ",
                            Namespace::XmlNs => "xmlns ",
                            _ => "",
                        };
                        let name = format!("{prefix}{}", doc.atom_str(a.name));
                        (name.encode_utf16().collect(), format!("{name}=\"{}\"", a.value))
                    })
                    .collect();
                attrs.sort();
                for (_, a) in attrs {
                    writeln!(out, "| {pad}  {a}").unwrap();
                }
                if let Some(c) = doc.template_contents(n) {
                    writeln!(out, "| {pad}  content").unwrap();
                    dump(doc, &doc.children(c).collect::<Vec<_>>(), depth + 2, out);
                }
                dump(doc, &doc.children(n).collect::<Vec<_>>(), depth + 1, out);
            }
            NodeKind::Text => writeln!(out, "| {pad}\"{}\"", doc.text(n).unwrap()).unwrap(),
            NodeKind::Comment if doc.instruction_target(n).is_some() => {
                let target = doc.instruction_target(n).unwrap();
                writeln!(out, "| {pad}<?{target} {}>", doc.text(n).unwrap()).unwrap()
            }
            NodeKind::Comment => {
                writeln!(out, "| {pad}<!-- {} -->", doc.text(n).unwrap()).unwrap()
            }
            NodeKind::Doctype => {
                let d = doc.doctype(n).unwrap();
                write!(out, "| {pad}<!DOCTYPE {}", d.name).unwrap();
                if !d.public_id.is_empty() || !d.system_id.is_empty() {
                    write!(out, " \"{}\" \"{}\"", d.public_id, d.system_id).unwrap();
                }
                out.push_str(">\n");
            }
            other => writeln!(out, "| {pad}{other:?}").unwrap(),
        }
    }
}

/// The trees that all ways to parse the test give.
fn trees(test: &TreeTest, scripting: bool) -> Vec<(&'static str, String)> {
    let limits = ParseLimits::default();
    let options = ParseOptions { encoding_hint: Some("utf-8"), scripting };
    let mut out = Vec::new();
    let Some(context) = &test.context else {
        let mut add = |name, doc: Document| {
            let mut tree = String::new();
            dump(&doc, &doc.children(doc.root()).collect::<Vec<_>>(), 0, &mut tree);
            out.push((name, tree));
        };
        add("whole", parse_html_limited(test.data.as_bytes(), &options, &limits));
        let mut parser = HtmlParser::new(&options, &limits);
        for b in test.data.as_bytes().chunks(1) {
            // Too short for the encoding to be known, so also cut below.
            parser.feed(b);
        }
        add("bytes", parser.finish());
        // `write` reaches the tokenizer in pieces, character by character.
        let mut parser = HtmlParser::new(&options, &limits);
        for c in test.data.chars() {
            parser.write(c.encode_utf8(&mut [0; 4]));
            parser.run_inserted(None);
        }
        add("characters", parser.finish());
        return out;
    };
    let base = b"<!DOCTYPE html>";
    for name in ["fragment", "fragment, fully"] {
        let mut doc = parse_html_limited(base, &options, &limits);
        let (ns, tag) = match context.split_once(' ') {
            Some(("svg", t)) => (Namespace::Svg, t),
            Some(("math", t)) => (Namespace::MathMl, t),
            _ => (Namespace::Html, &context[..]),
        };
        let tag: Atom = doc.intern(tag);
        let el = doc.create_element_ns(ns, tag);
        let nodes = match name {
            "fragment" => doc.parse_fragment(el, &test.data),
            _ => doc.parse_fragment_fully(el, &test.data, &limits).nodes,
        };
        let mut tree = String::new();
        dump(&doc, &nodes, 0, &mut tree);
        out.push((name, tree));
    }
    out
}

/// Attributes in a fixed order, as the files have them in an object.
fn sorted(mut tokens: Vec<TestToken>) -> Vec<TestToken> {
    for t in &mut tokens {
        if let TestToken::Start(_, attrs, _) = t {
            attrs.sort();
        }
    }
    tokens
}

/// Prints one line per file and returns (tests, failures by name).
fn report(kind: &str, results: BTreeMap<String, (usize, Vec<String>)>) -> (usize, Vec<String>) {
    let mut all = (0, Vec::new());
    for (file, (n, failed)) in results {
        if !failed.is_empty() {
            println!("{file}: {} of {n} failed", failed.len());
        }
        all.0 += n;
        all.1.extend(failed);
    }
    let passed = all.0 - all.1.len();
    println!("{kind}: {passed} of {} ({:.2}%)", all.0, passed as f64 * 100.0 / all.0 as f64);
    all
}

#[test]
fn tree_construction() {
    let mut results: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    for (file, text) in data("tree-construction", "dat") {
        let entry = results.entry(file.clone()).or_default();
        let mut tests = tree_tests(&text);
        for (_, i, old, new) in CHANGED.iter().filter(|c| c.0 == file) {
            assert!(tests[*i].tree.contains(old));
            tests[*i].tree = tests[*i].tree.replace(old, new);
        }
        for (i, test) in tests.iter().enumerate() {
            let modes = match test.script {
                Some(on) => vec![on],
                None => vec![false, true],
            };
            for scripting in modes {
                entry.0 += 1;
                let mut bad = Vec::new();
                for (way, tree) in trees(test, scripting) {
                    if tree != test.tree.trim_start_matches('\n') && !(tree.is_empty() && test.tree == "\n") {
                        bad.push(way);
                        if verbose() {
                            println!(
                                "--- {file} #{i} {way} scripting={scripting} context={:?}\n{}\nexpected:\n{}got:\n{tree}",
                                test.context, test.data, test.tree
                            );
                        }
                    }
                }
                if !bad.is_empty() {
                    entry.1.push(format!("{file} #{i} scripting={scripting} {bad:?}"));
                }
            }
        }
    }
    let (_, failed) = report("tree construction", results);
    assert!(failed.is_empty(), "{failed:#?}");
}

// ----- tokenizer -----

/// As much JSON as the test files need. Strings are UTF-16, as some have
/// surrogates without a partner.
#[derive(Clone, Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number,
    String(Vec<u16>),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn parse(text: &str) -> Json {
        let bytes: Vec<char> = text.chars().collect();
        let mut at = 0;
        Json::value(&bytes, &mut at)
    }

    fn space(s: &[char], at: &mut usize) {
        while s.get(*at).is_some_and(|c| c.is_ascii_whitespace() || *c == ',' || *c == ':') {
            *at += 1;
        }
    }

    fn value(s: &[char], at: &mut usize) -> Json {
        Json::space(s, at);
        let start = *at;
        *at += 1;
        match s[start] {
            '"' => {
                let mut out = Vec::new();
                loop {
                    let c = s[*at];
                    *at += 1;
                    match c {
                        '"' => return Json::String(out),
                        '\\' => {
                            let c = s[*at];
                            *at += 1;
                            out.push(match c {
                                'n' => 10,
                                'r' => 13,
                                't' => 9,
                                'b' => 8,
                                'f' => 12,
                                'u' => {
                                    let hex: String = s[*at..*at + 4].iter().collect();
                                    *at += 4;
                                    u16::from_str_radix(&hex, 16).unwrap()
                                }
                                c => c as u16,
                            });
                        }
                        c => out.extend_from_slice(c.encode_utf16(&mut [0; 2])),
                    }
                }
            }
            '[' => {
                let mut out = Vec::new();
                loop {
                    Json::space(s, at);
                    if s[*at] == ']' {
                        *at += 1;
                        return Json::Array(out);
                    }
                    out.push(Json::value(s, at));
                }
            }
            '{' => {
                let mut out = Vec::new();
                loop {
                    Json::space(s, at);
                    if s[*at] == '}' {
                        *at += 1;
                        return Json::Object(out);
                    }
                    let Json::String(key) = Json::value(s, at) else { panic!("key") };
                    out.push((String::from_utf16(&key).unwrap(), Json::value(s, at)));
                }
            }
            't' | 'n' => {
                *at = start + 4;
                if s[start] == 't' { Json::Bool(true) } else { Json::Null }
            }
            'f' => {
                *at = start + 5;
                Json::Bool(false)
            }
            _ => {
                while s.get(*at).is_some_and(|c| c.is_ascii_digit() || "+-.eE".contains(*c)) {
                    *at += 1;
                }
                Json::Number
            }
        }
    }

    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(o) => o.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn array(&self) -> &[Json] {
        match self {
            Json::Array(a) => a,
            _ => &[],
        }
    }

    /// `None` if it is no string or has a lone surrogate, with `\uXXXX` in it
    /// replaced once more if `escaped`.
    fn text(&self, escaped: bool) -> Option<String> {
        let Json::String(s) = self else { return None };
        if !escaped {
            return String::from_utf16(s).ok();
        }
        let (mut out, mut i) = (Vec::new(), 0);
        while i < s.len() {
            if s[i..].starts_with(&[b'\\' as u16, b'u' as u16]) {
                let hex = String::from_utf16(&s[i + 2..i + 6]).unwrap();
                out.push(u16::from_str_radix(&hex, 16).unwrap());
                i += 6;
            } else {
                out.push(s[i]);
                i += 1;
            }
        }
        String::from_utf16(&out).ok()
    }
}

fn expected(output: &Json, escaped: bool) -> Option<Vec<TestToken>> {
    let mut out = Vec::new();
    for t in output.array() {
        let t = t.array();
        let opt = |i: usize| match &t[i] {
            Json::Null => Some(None),
            s => s.text(escaped).map(Some),
        };
        let kind = t[0].text(false)?;
        out.push(match &kind[..] {
            "DOCTYPE" => TestToken::Doctype(opt(1)?, opt(2)?, opt(3)?, t[4] == Json::Bool(false)),
            "StartTag" => {
                let Json::Object(attrs) = &t[2] else { panic!("attributes") };
                let attrs = attrs.iter().map(|(k, v)| Some((k.clone(), v.text(escaped)?)));
                let closing = t.get(3) == Some(&Json::Bool(true));
                TestToken::Start(t[1].text(escaped)?, attrs.collect::<Option<_>>()?, closing)
            }
            "EndTag" => TestToken::End(t[1].text(escaped)?),
            "Comment" => TestToken::Comment(t[1].text(escaped)?),
            "ProcessingInstruction" => TestToken::Instruction(t[1].text(escaped)?, t[2].text(escaped)?),
            "Character" => TestToken::Text(t[1].text(escaped)?),
            other => panic!("{other}"),
        });
    }
    Some(out)
}

#[test]
fn tokens() {
    let mut results: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    let mut unrepresentable = 0;
    for (file, text) in data("tokenizer", "test") {
        let entry = results.entry(file.clone()).or_default();
        let json = Json::parse(&text);
        // `xmlViolationTests` are for parsers that make an XML infoset.
        for test in json.get("tests").map_or(&[][..], |t| t.array()) {
            let escaped = test.get("doubleEscaped") == Some(&Json::Bool(true));
            let name = test.get("description").unwrap().text(false).unwrap_or_default();
            let (Some(input), Some(want)) = (
                test.get("input").unwrap().text(escaped),
                expected(test.get("output").unwrap(), escaped).map(sorted),
            ) else {
                unrepresentable += 1;
                continue;
            };
            let states = test.get("initialStates").map_or(vec!["Data state".into()], |s| {
                s.array().iter().map(|s| s.text(false).unwrap()).collect()
            });
            let last = test.get("lastStartTag").and_then(|t| t.text(false));
            for state in states {
                entry.0 += 1;
                let bad = [usize::MAX, 1, 2, 3].into_iter().find_map(|piece| {
                    let got = sorted(tokenize_for_tests(&input, &state, last.as_deref(), piece));
                    (got != want).then_some((piece, got))
                });
                if let Some((piece, got)) = bad {
                    if verbose() {
                        println!("--- {file} {name:?} {state} by {piece}\n{input:?}\nexpected {want:?}\ngot      {got:?}");
                    }
                    entry.1.push(format!("{file} {name:?} {state}"));
                }
            }
        }
    }
    println!("{unrepresentable} tests have lone surrogates, which UTF-8 cannot express");
    let (_, failed) = report("tokenizer", results);
    assert!(failed.is_empty(), "{failed:#?}");
}
