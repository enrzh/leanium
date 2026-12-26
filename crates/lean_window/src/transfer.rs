//! Saved logins from the CSV files of other browsers, and into one.
//!
//! Chrome, Safari, Firefox and Bitwarden write tables that differ in their columns. A column
//! counts by its name in the first line, never by its place: a file of another kind is not
//! read at all, rather than with something in the wrong field. What a file may be is limited,
//! and all that a password was in is wiped.

use std::io::{Read, Write};
use std::path::Path;

use lean_ipc::secret::{Secret, Zeroizing, MAX_NAME, MAX_PASSWORD};
use lean_shell::security::Origin;
use lean_style::Url;

use crate::passwords::allowed;

/// Bytes of a file.
const MAX_FILE: u64 = 10 << 20;
const MAX_ROWS: usize = 10_000;
const MAX_COLUMNS: usize = 64;

/// The names of a column, in lower case: address, name, password, and what the row is.
const ADDRESS: &[&str] = &["url", "login_uri"];
const NAME: &[&str] = &["username", "login_username"];
const PASSWORD: &[&str] = &["password", "login_password"];
const KIND: &[&str] = &["type"];
/// What is not kept here: notes and the secrets of one-time codes.
const MORE: &[&str] = &["note", "notes", "otpauth", "login_totp"];

/// A login of a file.
#[derive(Debug, PartialEq)]
pub(crate) struct Login {
    pub origin: String,
    pub name: String,
    pub password: Secret,
}

/// What a file has.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Found {
    pub logins: Vec<Login>,
    /// Rows that are no login, or none for a page with `https`.
    pub left_out: usize,
    /// Logins with a note or a one-time code, which is not taken over.
    pub cut: usize,
}

type Cell = Zeroizing<String>;

/// The rows of a table, as RFC 4180 has it.
struct Rows<'a> {
    text: &'a str,
}

impl Rows<'_> {
    /// The next row, `None` after the last one.
    fn next(&mut self) -> Result<Option<Vec<Cell>>, &'static str> {
        // Empty lines are none.
        self.text = self.text.trim_start_matches(['\r', '\n']);
        if self.text.is_empty() {
            return Ok(None);
        }
        let mut row = Vec::new();
        loop {
            if row.len() >= MAX_COLUMNS {
                return Err("The file has too many columns");
            }
            row.push(self.cell()?);
            if let Some(rest) = self.text.strip_prefix(',') {
                self.text = rest;
                continue;
            }
            let rest = self.text.strip_prefix('\r').unwrap_or(self.text);
            let rest = rest.strip_prefix('\n').unwrap_or(rest);
            if !self.text.is_empty() && rest.len() == self.text.len() {
                return Err("The file is no proper table");
            }
            self.text = rest;
            return Ok(Some(row));
        }
    }

    fn cell(&mut self) -> Result<Cell, &'static str> {
        let Some(rest) = self.text.strip_prefix('"') else {
            let end = self.text.find([',', '\r', '\n']).unwrap_or(self.text.len());
            let (cell, rest) = self.text.split_at(end);
            self.text = rest;
            return Ok(Zeroizing::new(cell.to_owned()));
        };
        // Where it ends first, so that the memory for it never moves.
        let mut bytes = rest.bytes().enumerate();
        let end = loop {
            match bytes.next() {
                None => return Err("The file ends in the middle of a row"),
                Some((i, b'"')) if rest.as_bytes().get(i + 1) != Some(&b'"') => break i,
                // Two of them stand for one.
                Some((_, b'"')) => {
                    bytes.next();
                }
                Some(_) => {}
            }
        };
        let (mut inside, after) = rest.split_at(end);
        let mut cell = Zeroizing::new(String::with_capacity(end));
        while let Some((before, more)) = inside.split_once("\"\"") {
            cell.push_str(before);
            cell.push('"');
            inside = more;
        }
        cell.push_str(inside);
        self.text = after.get(1..).unwrap_or("");
        Ok(cell)
    }
}

/// The origin that a login of another browser is for. What was saved for a page without
/// `https` is taken for the same host with it.
fn origin_of(address: &str) -> Option<String> {
    // Bitwarden puts several into one cell.
    address.split(',').take(32).find_map(|a| {
        let a = a.trim();
        let mut url = Url::parse(a).or_else(|_| Url::parse(&format!("https://{a}"))).ok()?;
        let origin = Origin::of(&url).to_string();
        if url.scheme() == "http" && !allowed(&origin) && url.port().is_none() {
            url = Url::parse(&format!("https://{}", url.host_str()?)).ok()?;
        }
        let origin = Origin::of(&url);
        Some(origin.to_string()).filter(|o| !origin.is_opaque() && allowed(o))
    })
}

/// The logins of a table.
pub(crate) fn parse(text: &str) -> Result<Found, &'static str> {
    let mut rows = Rows { text: text.strip_prefix('\u{feff}').unwrap_or(text) };
    let head = rows.next()?.unwrap_or_default();
    let place = |names: &[&str]| head.iter().position(|c| names.iter().any(|n| c.trim().eq_ignore_ascii_case(n)));
    let (Some(address), Some(name), Some(password)) = (place(ADDRESS), place(NAME), place(PASSWORD)) else {
        return Err("This is no file with passwords of a browser that is known");
    };
    let kind = place(KIND);
    let more: Vec<usize> =
        (0..head.len()).filter(|&i| head.get(i).is_some_and(|c| MORE.iter().any(|n| c.trim().eq_ignore_ascii_case(n)))).collect();
    let mut found = Found::default();
    let mut count = 0;
    while let Some(row) = rows.next()? {
        count += 1;
        if count > MAX_ROWS {
            return Err("The file has too many rows");
        }
        let cell = |i: usize| row.get(i).map_or("", |c| c.as_str());
        let is_login = row.len() == head.len() && kind.is_none_or(|k| cell(k).eq_ignore_ascii_case("login"));
        let fits = cell(name).len() <= MAX_NAME && (1..=MAX_PASSWORD).contains(&cell(password).len());
        match origin_of(cell(address)).filter(|_| is_login && fits) {
            Some(origin) => {
                found.cut += usize::from(more.iter().any(|&i| !cell(i).trim().is_empty()));
                found.logins.push(Login { origin, name: cell(name).to_owned(), password: Secret::new(cell(password)) });
            }
            None => found.left_out += 1,
        }
    }
    Ok(found)
}

/// Reads the file that the user has chosen.
pub(crate) fn read(path: &Path) -> Result<Found, String> {
    let size = std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len()).ok_or("There is no such file")?;
    if size > MAX_FILE {
        return Err("The file is too large".into());
    }
    let file = std::fs::File::open(path).map_err(|e| format!("Cannot read the file: {e}"))?;
    // It never grows, which would leave a copy behind.
    let mut bytes = Zeroizing::new(vec![0u8; size as usize]);
    file.take(size).read_exact(&mut bytes).map_err(|e| format!("Cannot read the file: {e}"))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "The file is no text in UTF-8")?;
    Ok(parse(text)?)
}

/// A table as Chrome writes it, which the others read too.
pub(crate) fn table(logins: &[Login]) -> Zeroizing<Vec<u8>> {
    const HEAD: &str = "name,url,username,password,note\r\n";
    let most = |l: &Login| 2 * (2 * l.origin.len() + l.name.len() + l.password.expose().len()) + 24;
    let mut out = Zeroizing::new(Vec::with_capacity(HEAD.len() + logins.iter().map(most).sum::<usize>()));
    out.extend_from_slice(HEAD.as_bytes());
    for l in logins {
        let host = l.origin.split_once("://").map_or(l.origin.as_str(), |o| o.1);
        for (i, parts) in [[host, ""], [l.origin.as_str(), "/"], [l.name.as_str(), ""], [l.password.expose(), ""]].iter().enumerate() {
            out.extend_from_slice(if i > 0 { ",\"" } else { "\"" }.as_bytes());
            for b in parts.iter().flat_map(|p| p.bytes()) {
                if b == b'"' {
                    out.push(b);
                }
                out.push(b);
            }
            out.push(b'"');
        }
        out.extend_from_slice(b",\r\n");
    }
    out
}

/// Writes the table to where the user wants it, all of it or nothing. Nobody else on this
/// machine can read the file.
pub(crate) fn write(path: &Path, table: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?.to_string_lossy();
    let part = path.with_file_name(format!(".{name}.{}.part", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&part)?;
    let done = file.write_all(table).and_then(|()| file.sync_all()).and_then(|()| std::fs::rename(&part, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str) -> Vec<(String, String, String)> {
        parse(text).unwrap().logins.into_iter().map(|l| (l.origin, l.name, l.password.expose().to_owned())).collect()
    }

    fn one(origin: &str, name: &str, password: &str) -> Vec<(String, String, String)> {
        vec![(origin.into(), name.into(), password.into())]
    }

    #[test]
    fn files_of_the_four() {
        let chrome = "name,url,username,password,note\na.test,https://a.test/login,me,made up,\n";
        let safari = "Title,URL,Username,Password,Notes,OTPAuth\r\na.test (me),https://a.test/,me,made up,,\r\n";
        let firefox = "\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\",\"guid\",\"timeCreated\",\"timeLastUsed\",\"timePasswordChanged\"\r\n\"https://a.test\",\"me\",\"made up\",,\"https://a.test\",\"{0}\",\"1\",\"1\",\"1\"";
        let bitwarden = "folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n,,login,A,,,0,\"androidapp://x,https://a.test\",me,made up,\n,,note,N,secret,,0,,,,\n";
        for text in [chrome, safari, firefox, bitwarden] {
            assert_eq!(all(text), one("https://a.test", "me", "made up"), "{text}");
        }
        assert_eq!(parse(bitwarden).unwrap().left_out, 1);
        assert_eq!(parse(bitwarden).unwrap().cut, 0, "none of the logins has a note");
        let more = "Title,URL,Username,Password,Notes,OTPAuth\na,https://a.test/,me,x,,otpauth://totp/x\nb,https://b.test/,me,x,words,\nc,https://c.test/,me,x, ,\n";
        let found = parse(more).unwrap();
        assert_eq!((found.logins.len(), found.cut), (3, 2));
        // The order says nothing.
        assert_eq!(all("\u{feff}password,note,username,url\nmade up,x,me,https://a.test"), one("https://a.test", "me", "made up"));
    }

    #[test]
    fn what_is_in_quotes() {
        let text = "url,username,password\n\"https://a.test\",\"a,b\nc\",\"\"\"x\"\",\"\"\"\"\"\n\n";
        assert_eq!(all(text), one("https://a.test", "a,b\nc", "\"x\",\"\""));
        assert_eq!(all("url,username,password\nhttps://a.test,,\u{fc}\u{1f511}"), one("https://a.test", "", "\u{fc}\u{1f511}"));
    }

    #[test]
    fn addresses_with_and_without_https() {
        for (address, origin) in [
            ("http://a.test/x", Some("https://a.test")),
            ("http://a.test:8080/", None),
            ("http://localhost:3000/", Some("http://localhost:3000")),
            ("a.test", Some("https://a.test")),
            ("https://a.test:444/x", Some("https://a.test:444")),
            ("android://hash@com.x/", None),
            ("ftp://a.test", None),
            ("", None),
        ] {
            assert_eq!(origin_of(address).as_deref(), origin, "{address}");
        }
    }

    #[test]
    fn hostile_files_end_in_an_error_or_in_nothing() {
        const HEAD: &str = "url,username,password\n";
        for bad in [
            "".to_owned(),
            "\n\n".into(),
            "<html>".into(),
            "a,b,c\n1,2,3".into(),
            "url,username\nhttps://a.test,me".into(),
            format!("{HEAD}\"https://a.test"),
            format!("{HEAD}\"https://a.test\"x,me,p"),
            format!("{HEAD}{}", ",".repeat(1000)),
            format!("{HEAD}{}", "x,y,z\n".repeat(MAX_ROWS + 1)),
        ] {
            assert!(parse(&bad).is_err(), "{:?}", bad.chars().take(60).collect::<String>());
        }
        let long = "x".repeat(MAX_PASSWORD + 1);
        for odd in ["https://a.test,me".into(), "https://a.test,me,p,more".into(), "https://a.test,me,".into(), format!("https://a.test,me,{long}"), format!("https://a.test,{long},p"), "\u{0},\u{0},\u{0}".into()] {
            let found = parse(&format!("{HEAD}{odd}")).unwrap();
            assert_eq!((found.logins.len(), found.left_out), (0, 1), "{:?}", odd.chars().take(60).collect::<String>());
        }
    }

    #[test]
    fn what_is_written_can_be_read() {
        let login = |origin: &str, name: &str, password: &str| Login { origin: origin.into(), name: name.into(), password: Secret::new(password) };
        let logins = vec![login("https://a.test", "m\"e", "made, up\"\"\n"), login("http://localhost:81", "", "\u{fc}")];
        let bytes = table(&logins);
        assert_eq!(parse(std::str::from_utf8(&bytes).unwrap()).unwrap(), Found { logins, ..Found::default() });

        let dir = std::env::temp_dir().join(format!("lean_window-transfer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.csv");
        std::fs::write(&path, "before").unwrap();
        write(&path, &bytes).unwrap();
        assert_eq!(read(&path).unwrap().logins.len(), 2);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(read(&dir).is_err() && read(&dir.join("none")).is_err() && write(&dir.join("none/x"), b"x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
