//! Deterministic synthetic inputs shared by the examples.
//!
//! Words follow a Zipf-like distribution over a generated vocabulary, so the
//! text is not unrealistically repetitive.
#![allow(dead_code)]

use std::fmt::Write;

/// xorshift64*.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.max(1))
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: usize) -> usize {
        ((self.next() >> 32) as usize * n) >> 32
    }

    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// An index below `n`; index `i` has weight of about `1 / (i + 1)`.
    pub fn zipf(&mut self, n: usize) -> usize {
        ((n as f64 + 1.0).powf(self.unit()) as usize - 1).min(n - 1)
    }
}

pub struct Words {
    list: Vec<String>,
    pub rng: Rng,
}

impl Words {
    pub fn new(seed: u64) -> Self {
        const SYL: [&str; 40] = [
            "ta", "re", "in", "o", "mer", "lin", "sta", "ver", "de", "con", "tion", "al", "pro",
            "is", "en", "ka", "ness", "un", "ment", "ar", "li", "su", "per", "qui", "ble", "for",
            "ex", "ter", "mo", "ing", "ch", "ive", "ous", "ga", "pla", "we", "ed", "ly", "no", "ü",
        ];
        let mut rng = Rng::new(seed);
        let list = (0..8000)
            .map(|i| {
                let n = if i < 60 { 1 } else { 1 + rng.below(4) };
                (0..n).map(|_| SYL[rng.below(SYL.len())]).collect()
            })
            .collect();
        Words { list, rng }
    }

    pub fn word(&mut self) -> &str {
        let i = self.rng.zipf(self.list.len());
        &self.list[i]
    }

    pub fn sentence(&mut self, words: usize) -> String {
        let mut s = String::new();
        for i in 0..words {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(self.word());
        }
        s.push('.');
        s
    }
}

/// An application-like page with about `elements` elements: a list of cards
/// with utility classes, links, images, buttons and data attributes.
pub fn big_page(elements: usize) -> String {
    let mut w = Words::new(7);
    let mut h = String::from("<!DOCTYPE html><html lang=en><head><title>Results</title></head><body><main class=\"feed grid\">\n");
    // Every card is 13 elements.
    for i in 0..elements / 13 {
        let user = w.rng.zipf(3000);
        let (name, title) = (w.sentence(2), w.sentence(6));
        let n = 8 + w.rng.below(25);
        let body = w.sentence(n);
        let kind = ["primary", "secondary", "ghost"][w.rng.below(3)];
        let _ = writeln!(
            h,
            "<article class=\"card flex flex-col p-4 rounded shadow-sm\" data-testid=\"card\" data-id=\"{id}\" role=\"article\">\
             <header class=\"card-head flex items-center\"><img class=\"avatar w-8 h-8\" src=\"https://cdn.example.com/avatars/{user}/64.png\" alt=\"\" loading=\"lazy\" width=\"32\" height=\"32\">\
             <a class=\"link text-sm\" href=\"/users/{user}\">{name}</a><time class=\"muted text-xs\" datetime=\"2026-{m:02}-{d:02}\">{ago} hours ago</time></header>\
             <h3 class=\"title text-lg\"><a class=\"link\" href=\"/posts/{id}\" style=\"color: inherit\">{title}</a></h3>\
             <p class=\"body text-base\">{body}</p>\
             <footer class=\"card-foot flex gap-2\"><button type=\"button\" class=\"btn btn-{kind}\" aria-label=\"Like\"><span class=\"icon icon-like\"></span>Like</button>\
             <button type=\"button\" class=\"btn btn-ghost\" aria-label=\"Share\"><span class=\"icon icon-share\"></span>Share</button></footer></article>",
            id = 900_000 + i * 7,
            m = 1 + w.rng.below(12),
            d = 1 + w.rng.below(28),
            ago = 1 + w.rng.below(23),
        );
    }
    h.push_str("</main></body></html>");
    h
}

/// A long encyclopedia-style article.
pub fn article(paragraphs: usize) -> String {
    let mut w = Words::new(11);
    let mut h = String::from(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>An article</title>\n\
         <meta name=\"viewport\" content=\"width=device-width\">\n<link rel=\"stylesheet\" href=\"/s/site.css\">\n</head>\n<body>\n\
         <nav class=\"site-nav\"><ul><li><a href=\"/\">Home</a></li><li><a href=\"/topics\">Topics</a></li><li><a href=\"/about\">About</a></li></ul></nav>\n<article class=\"post\">\n",
    );
    for i in 0..paragraphs {
        if i % 6 == 0 {
            let t = w.sentence(4);
            let _ = writeln!(h, "<h2 id=\"section-{}\">{t}</h2>", i / 6);
        }
        if i % 9 == 4 {
            let t = w.sentence(9);
            let _ = writeln!(h, "<figure class=\"wide\"><img src=\"/img/{i}.jpg\" alt=\"{t}\" width=\"1200\" height=\"800\"><figcaption>{t}</figcaption></figure>");
        }
        h.push_str("<p>");
        for _ in 0..3 + w.rng.below(4) {
            let n = 6 + w.rng.below(18);
            h.push_str(&w.sentence(n));
            match w.rng.below(4) {
                0 => {
                    let (a, b) = (w.word().to_owned(), w.sentence(2));
                    let _ = write!(h, " <a href=\"/wiki/{a}\" title=\"{a}\">{b}</a>");
                }
                1 => {
                    let n = w.rng.below(400);
                    let _ = write!(h, "<sup class=\"reference\" id=\"cite-{n}\"><a href=\"#note-{n}\">[{n}]</a></sup>");
                }
                2 => {
                    let b = w.sentence(2);
                    let _ = write!(h, " <em>{b}</em>");
                }
                _ => {}
            }
            h.push(' ');
        }
        h.push_str("</p>\n");
    }
    h.push_str("</article>\n</body>\n</html>\n");
    h
}

pub fn css(rules: usize) -> String {
    let mut w = Words::new(13);
    let mut s = String::from(
        ".card{border:1px solid #ddd;margin:8px;padding:16px}.flex{display:flex}.btn{color:#fff;background:#06c;border-radius:4px}\
         .muted{color:#777}.text-sm{font-size:14px}.text-xs{font-size:12px}.text-lg{font-size:18px}h3{margin:4px 0}\n",
    );
    const PROPS: [&str; 16] = [
        "color",
        "background-color",
        "margin",
        "padding",
        "border",
        "font-size",
        "line-height",
        "display",
        "position",
        "width",
        "height",
        "opacity",
        "transition",
        "box-shadow",
        "border-radius",
        "z-index",
    ];
    for _ in 0..rules {
        let (a, b) = (w.word().to_owned(), w.word().to_owned());
        let _ = write!(s, ".{a}-{b}");
        if w.rng.below(3) == 0 {
            let c = w.word().to_owned();
            let _ = write!(s, ":hover > .{c}");
        }
        s.push_str(" {\n");
        for _ in 0..1 + w.rng.below(6) {
            let p = PROPS[w.rng.zipf(PROPS.len())];
            let v = match p {
                "color" | "background-color" => format!("#{:06x}", w.rng.below(4000) * 4093),
                "display" => ["flex", "block", "none", "inline-block"][w.rng.below(4)].into(),
                "position" => ["relative", "absolute"][w.rng.below(2)].into(),
                "transition" => format!("opacity .{}s ease-in-out", 1 + w.rng.below(5)),
                "box-shadow" => format!(
                    "0 {}px {}px rgba(0, 0, 0, .1)",
                    w.rng.below(8),
                    w.rng.below(24)
                ),
                "opacity" | "z-index" | "line-height" => format!("{}", w.rng.below(10)),
                _ => format!("{}px", w.rng.zipf(64)),
            };
            let _ = writeln!(s, "  {p}: {v};");
        }
        s.push_str("}\n");
    }
    s
}

pub fn json(records: usize) -> String {
    let mut w = Words::new(17);
    let mut s = String::from("{\"items\":[");
    for i in 0..records {
        let (a, b) = (w.sentence(2), w.sentence(12));
        let _ = write!(
            s,
            "{}{{\"id\":{},\"author\":{{\"name\":\"{a}\",\"verified\":{}}},\"text\":\"{b}\",\"likes\":{},\"createdAt\":\"2026-03-{:02}T{:02}:{:02}:00Z\",\"tags\":[\"{}\"]}}",
            if i > 0 { "," } else { "" },
            w.rng.next() >> 16,
            i % 7 == 0,
            w.rng.zipf(100_000),
            1 + w.rng.below(28),
            w.rng.below(24),
            w.rng.below(60),
            i % 40,
        );
    }
    s.push_str("]}");
    s
}

/// RGBA pixels of 256x256 tiles as a page raster gives them: flat background,
/// text-like marks and, in one tile out of four, a noisy photo.
pub fn tiles(count: usize) -> Vec<u8> {
    let mut rng = Rng::new(23);
    let mut out = Vec::with_capacity(count * 256 * 256 * 4);
    for t in 0..count {
        for y in 0..256usize {
            for x in 0..256usize {
                let px = if t % 4 == 3 {
                    let n = rng.below(7) as u8;
                    [
                        (x / 2) as u8 + n,
                        (y / 2) as u8 + 60 + n,
                        ((x + y) / 4) as u8 + n,
                        255,
                    ]
                } else if y % 24 < 14 && x > 12 && x < 230 && rng.below(3) == 0 {
                    let v = (rng.below(16) * 15) as u8;
                    [v, v, v, 255]
                } else {
                    [255, 255, 255, 255]
                };
                out.extend_from_slice(&px);
            }
        }
    }
    out
}
