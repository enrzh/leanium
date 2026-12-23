//! Compares the tokenizer with that of `html5ever` on random markup, cut in
//! different ways.

use std::cell::RefCell;

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::{self, RawKind, State};
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use lean_dom::{tokenize_for_tests, TestToken};

#[derive(Default)]
struct Sink(RefCell<Vec<TestToken>>);

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let string = |s: Option<StrTendril>| s.map(|s| s.to_string());
        let token = match token {
            Token::CharacterTokens(s) if s.is_empty() => return TokenSinkResult::Continue,
            Token::CharacterTokens(s) => TestToken::Text(s.to_string()),
            Token::NullCharacterToken => TestToken::Text("\0".into()),
            Token::ParseError(_) | Token::EOFToken => return TokenSinkResult::Continue,
            Token::CommentToken(s) => TestToken::Comment(s.to_string()),
            Token::DoctypeToken(d) => TestToken::Doctype(
                string(d.name),
                string(d.public_id),
                string(d.system_id),
                d.force_quirks,
            ),
            Token::TagToken(t) if t.kind == TagKind::EndTag => TestToken::End(t.name.to_string()),
            Token::TagToken(t) => TestToken::Start(
                t.name.to_string(),
                t.attrs.iter().map(|a| (a.name.local.to_string(), a.value.to_string())).collect(),
                t.self_closing,
            ),
        };
        let mut out = self.0.borrow_mut();
        match (out.last_mut(), token) {
            (Some(TestToken::Text(all)), TestToken::Text(s)) => all.push_str(&s),
            (_, token) => out.push(token),
        }
        TokenSinkResult::Continue
    }
}

fn reference(input: &str, state: State) -> Vec<TestToken> {
    let options = TokenizerOpts {
        discard_bom: false,
        initial_state: Some(state),
        last_start_tag_name: Some("script".into()),
        ..Default::default()
    };
    let tokenizer = Tokenizer::new(Sink::default(), options);
    let queue = BufferQueue::default();
    queue.push_back(StrTendril::from_slice(input));
    let _ = tokenizer.feed(&queue);
    tokenizer.end();
    tokenizer.sink.0.into_inner()
}

#[test]
fn random_markup_gives_the_same_tokens() {
    const PIECES: [&str; 74] = [
        "<", ">", "/", "!", "-", "--", "=", "\"", "'", " ", "\n", "\r", "\r\n", "\0", "&", "#",
        ";", "a", "B", "é", "😀", "x", "0", "9", "<a ", "</a>", "<b>", "</", "<!--", "-->",
        "--!>", "<!-", "<!DOCTYPE", " html", " PUBLIC", "system ", "<![CDATA[", "]]>", "]",
        "&amp;", "&lt", "&notit;", "&not", "&#x41;", "&#65", "&#0;", "&#x80;", "&#xD800;",
        "&#99999999999;", "&#x", "&#", "&copy=", "&ampx", "<script", "</script", "</SCRIPT>",
        "script", "</scripts>", " id=x", " ID='y'", " c=\"a&amp;b\"", " d=\"?a=1&b=2\"", "/>",
        "=\"&amp", "\t", "\u{c}", "text", "&acE;", "&NotEqualTilde;", "<p\r\nq\r=\r\nw>",
        "=\"a\r\nb\"", "</>", "</ ", "<A HREF=x>",
    ];
    let states = [
        ("Data state", states::Data),
        ("RCDATA state", states::RawData(RawKind::Rcdata)),
        ("RAWTEXT state", states::RawData(RawKind::Rawtext)),
        ("Script data state", states::RawData(RawKind::ScriptData)),
        ("PLAINTEXT state", states::Plaintext),
        ("CDATA section state", states::CdataSection),
    ];
    let rounds = if cfg!(debug_assertions) { 60_000 } else { 1_000_000 };
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % n
    };
    for _ in 0..rounds {
        let n = 1 + random(14);
        let input: String = (0..n).map(|_| PIECES[random(PIECES.len())]).collect();
        let (name, state) = states[if random(2) == 0 { 0 } else { random(states.len()) }];
        let want = reference(&input, state);
        for piece in [usize::MAX, 1, 2, 5] {
            let got = tokenize_for_tests(&input, name, Some("script"), piece);
            assert_eq!(got, want, "{input:?} from {name} by {piece}");
        }
    }
}
