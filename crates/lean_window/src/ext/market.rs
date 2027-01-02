//! Extensions from the Chrome Web Store: the name of one in what the user has typed, and its
//! package.
//!
//! The store is asked only when the user has said so, for the one extension that they have named,
//! and without cookies. What comes counts only if the package is signed with the key that the
//! name comes from, see `lean_update::package`.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use lean_net::{AddressPolicy, AddressSpace, CacheMode, Client, IdleTimeout, RedirectMode, Request, RequestCookies, UserAgent};
use lean_style::Url;
use lean_update::package;

use super::installed::is_id;

/// Where packages are; `%s` stands for the name, and `%v` for the version of Chrome whose
/// interfaces are meant.
pub const ADDRESS: &str =
    "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=%v&acceptformat=crx3&x=id%3D%s%26uc";
/// The pages of the store.
const SHOPS: [&str; 2] = ["chromewebstore.google.com", "chrome.google.com"];
const MAX_HOPS: usize = 5;
/// Longest wait for more bytes, and for all.
const PATIENCE: Duration = Duration::from_secs(20);
const WHOLE: Duration = Duration::from_secs(300);

/// The name of the extension that is meant: by itself, or in an address of the store.
pub fn id_in(text: &str) -> Option<String> {
    let text = text.trim();
    if is_id(text) {
        return Some(text.to_owned());
    }
    // People copy it without the scheme.
    let whole = if text.contains("://") { text.to_owned() } else { format!("https://{text}") };
    let url = Url::parse(&whole).ok().filter(|u| matches!(u.scheme(), "http" | "https"))?;
    if !url.host_str().is_some_and(|h| SHOPS.contains(&h)) {
        return None;
    }
    // The name that people read comes before it, and may look like one.
    url.path_segments()?.filter(|part| is_id(part)).last().map(str::to_owned)
}

/// The version that the store is told.
fn version() -> String {
    let agent = UserAgent::Chrome.header();
    let found = agent.split_once("Chrome/").and_then(|(_, rest)| rest.split(' ').next());
    found.unwrap_or("120.0.0.0").to_owned()
}

/// Gets the package of an extension. `address` is [`ADDRESS`], or that of a test; where that
/// leads has to have the same scheme.
///
/// # Errors
///
/// Says to the user why there is none.
pub fn fetch(client: &Client, address: &str, id: &str) -> Result<Vec<u8>, String> {
    let first = address.replace("%v", &version()).replace("%s", id);
    let mut url = Url::parse(&first).map_err(|_| "The address of the store is none")?;
    let scheme = url.scheme().to_owned();
    let end = Instant::now() + WHOLE;
    for hop in 0..=MAX_HOPS {
        if url.scheme() != scheme {
            return Err("The store leads to an address that is not safe".into());
        }
        let mut r = Request::get(url.as_str());
        r.headers = vec![("Accept".into(), "*/*".into()), ("Accept-Encoding".into(), "identity".into())];
        r.max_response_bytes = Some(usize::try_from(package::MAX_PACKED).unwrap_or(usize::MAX));
        r.idle_timeout = IdleTimeout::After(PATIENCE);
        r.redirects = RedirectMode::Manual;
        r.cookies = RequestCookies::Omit;
        r.cache_mode = CacheMode::NoStore;
        r.cache_partition = Some("extensions".into());
        r.disk_cache = false;
        if hop > 0 && scheme == "https" {
            // Nobody leads into the network of the user.
            r.addresses = AddressPolicy::AtLeast(AddressSpace::Public);
        }
        let (leads, why) = (RefCell::new(None), RefCell::new(None::<String>));
        let mut bytes = Vec::new();
        let result = client.fetch_streaming(
            &r,
            |head, _| match head.status {
                301 | 302 | 303 | 307 | 308 => {
                    *leads.borrow_mut() = Some(head.header("location").map(str::to_owned));
                    false
                }
                200 => true,
                // This is how the store says that it has none for this browser.
                204 | 404 => {
                    *why.borrow_mut() = Some("The store has no such extension, or none for this version".into());
                    false
                }
                status => {
                    *why.borrow_mut() = Some(format!("The store answered with {status}"));
                    false
                }
            },
            |data| {
                bytes.extend_from_slice(data);
                let in_time = Instant::now() < end;
                if !in_time {
                    *why.borrow_mut() = Some("The store is too slow".into());
                }
                in_time
            },
        );
        if let Some(location) = leads.into_inner() {
            url = location.and_then(|l| url.join(&l).ok()).ok_or("The store leads nowhere")?;
            continue;
        }
        if let Some(why) = why.into_inner() {
            return Err(why);
        }
        return match result {
            Ok(_) if bytes.is_empty() => Err("The store has no such extension, or none for this version".into()),
            Ok(_) => Ok(bytes),
            Err(e) => Err(format!("The store cannot be reached: {e}")),
        };
    }
    Err("The store leads around in circles".into())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    #[test]
    fn the_name_is_found_in_what_people_copy() {
        for text in [
            ID.to_owned(),
            format!("  {ID}\n"),
            format!("https://chromewebstore.google.com/detail/some-name/{ID}"),
            format!("https://chromewebstore.google.com/detail/{ID}?hl=de&x=1#y"),
            format!("chromewebstore.google.com/detail/some-name/{ID}/reviews"),
            format!("https://chrome.google.com/webstore/detail/some-name/{ID}"),
            format!("https://chromewebstore.google.com/detail/{}/{ID}", "a".repeat(32)),
        ] {
            assert_eq!(id_in(&text).as_deref(), Some(ID), "{text}");
        }
        for text in [
            String::new(),
            "some name".into(),
            ID[1..].to_owned(),
            format!("{ID}a"),
            ID.replace('a', "z"),
            format!("https://chromewebstore.google.com.evil.test/detail/x/{ID}"),
            format!("https://evil.test/?https://chromewebstore.google.com/detail/{ID}"),
            format!("file://chromewebstore.google.com/{ID}"),
            "https://chromewebstore.google.com/category/extensions".into(),
        ] {
            assert_eq!(id_in(&text), None, "{text}");
        }
        let all = ADDRESS.replace("%v", &version()).replace("%s", ID);
        assert!(Url::parse(&all).is_ok() && all.ends_with(&format!("x=id%3D{ID}%26uc")) && !version().is_empty());
    }

    /// A server that gives each request the next answer.
    fn serve(answers: Vec<String>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let n = stream.read(&mut [0; 4096]).unwrap_or(0);
                assert!(n > 0);
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        at
    }

    fn answer(status: &str, more: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\n{more}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn a_package_comes_over_detours_of_the_same_scheme_only() {
        let client = Client::new(Default::default());
        let at = serve(vec![answer("302 X", "location: /there\r\n", ""), answer("200 OK", "content-type: application/x-chrome-extension\r\n", "Cr24 and so on")]);
        assert_eq!(fetch(&client, &format!("{at}/%s?%v"), ID).unwrap(), b"Cr24 and so on");
        let at = serve(vec![answer("302 X", "location: ftp://127.0.0.1/there\r\n", "")]);
        assert!(fetch(&client, &format!("{at}/%s"), ID).unwrap_err().contains("not safe"));
        for (status, body, why) in [("204 No Content", "", "no such extension"), ("404 X", "no", "no such extension"), ("500 X", "no", "with 500"), ("200 OK", "", "no such extension")] {
            let at = serve(vec![answer(status, "", body)]);
            let said = fetch(&client, &format!("{at}/%s"), ID).unwrap_err();
            assert!(said.contains(why), "{status}: {said}");
        }
        let round = answer("302 X", "location: /again\r\n", "");
        let at = serve(vec![round; MAX_HOPS + 1]);
        assert!(fetch(&client, &format!("{at}/%s"), ID).unwrap_err().contains("circles"));
    }
}
