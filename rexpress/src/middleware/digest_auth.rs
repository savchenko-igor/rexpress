use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use super::basic_auth::same;
use crate::{HttpError, Next, Request, Response, http, session::random_bytes};

const LIFETIME: u64 = 300;
const WINDOW: u64 = 128;

const SHIFTS: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
const SINES: [u32; 64] = [
    0xD76A_A478, 0xE8C7_B756, 0x2420_70DB, 0xC1BD_CEEE, 0xF57C_0FAF, 0x4787_C62A, 0xA830_4613, 0xFD46_9501,
    0x6980_98D8, 0x8B44_F7AF, 0xFFFF_5BB1, 0x895C_D7BE, 0x6B90_1122, 0xFD98_7193, 0xA679_438E, 0x49B4_0821,
    0xF61E_2562, 0xC040_B340, 0x265E_5A51, 0xE9B6_C7AA, 0xD62F_105D, 0x0244_1453, 0xD8A1_E681, 0xE7D3_FBC8,
    0x21E1_CDE6, 0xC337_07D6, 0xF4D5_0D87, 0x455A_14ED, 0xA9E3_E905, 0xFCEF_A3F8, 0x676F_02D9, 0x8D2A_4C8A,
    0xFFFA_3942, 0x8771_F681, 0x6D9D_6122, 0xFDE5_380C, 0xA4BE_EA44, 0x4BDE_CFA9, 0xF6BB_4B60, 0xBEBF_BC70,
    0x289B_7EC6, 0xEAA1_27FA, 0xD4EF_3085, 0x0488_1D05, 0xD9D4_D039, 0xE6DB_99E5, 0x1FA2_7CF8, 0xC4AC_5665,
    0xF429_2244, 0x432A_FF97, 0xAB94_23A7, 0xFC93_A039, 0x655B_59C3, 0x8F0C_CC92, 0xFFEF_F47D, 0x8584_5DD1,
    0x6FA8_7E4F, 0xFE2C_E6E0, 0xA301_4314, 0x4E08_11A1, 0xF753_7E82, 0xBD3A_F235, 0x2AD7_D2BB, 0xEB86_D391,
];

pub struct DigestAuth {
    realm: String,
    users: Vec<(String, [u8; 16])>,
}

impl DigestAuth {
    pub fn new(realm: &str) -> Self {
        Self { realm: realm.to_owned(), users: Vec::new() }
    }

    pub fn user(mut self, name: &str, password: &str) -> Self {
        let hash = md5(format!("{name}:{}:{password}", self.realm).as_bytes());
        self.users.push((name.to_owned(), hash));
        self
    }

    pub fn user_hash(mut self, name: &str, hash: &str) -> Self {
        let Some(hash) = from_hex(hash) else {
            panic!(r#"digest_auth: the hash of {name} is md5("{name}:{}:password") in 32 hex digits"#, self.realm);
        };
        self.users.push((name.to_owned(), hash));
        self
    }

    fn verify(&self, req: &Request, nonces: &Nonces) -> Result<String, bool> {
        let fields = req.header("authorization").and_then(credentials).ok_or(false)?;
        let [Some(user), Some(realm), Some(nonce), Some(uri), Some(response), Some(qop), Some(nc), Some(cnonce)] =
            ["username", "realm", "nonce", "uri", "response", "qop", "nc", "cnonce"].map(|name| field(&fields, name))
        else {
            return Err(false);
        };
        let offered = realm == self.realm
            && field(&fields, "algorithm").is_none_or(|algorithm| algorithm.eq_ignore_ascii_case("MD5"))
            && qop.eq_ignore_ascii_case("auth")
            && aims_at(uri, req);
        let hash = self.users.iter().fold(None, |found, (name, hash)| same(name, user).then_some(hash).or(found));
        let (true, Some(hash), Some(count)) = (offered, hash, counter(nc)) else {
            return Err(false);
        };
        if !same(&expected(hash, nonce, nc, cnonce, qop, &req.method, uri), &response.to_ascii_lowercase()) {
            return Err(false);
        }
        if !nonces.accept(nonce, count) {
            return Err(true);
        }
        Ok(user.to_owned())
    }
}

pub fn digest_auth(
    options: DigestAuth,
) -> impl Fn(&mut Request, &mut Response, Next<'_>) -> crate::Result + Send + Sync + 'static {
    if options.users.is_empty() {
        panic!(r#"digest_auth: add a user, such as DigestAuth::new("Files").user("ann", "secret")"#);
    }
    let realm = quote(&options.realm);
    let nonces = Nonces::new();
    move |req, res, next| match options.verify(req, &nonces) {
        Ok(user) => {
            req.locals.insert("user", user);
            next.run(req, res);
            Ok(())
        }
        Err(stale) => {
            let (nonce, stale) = (nonces.issue(), if stale { ", stale=true" } else { "" });
            res.set_header(
                "WWW-Authenticate",
                format!(r#"Digest realm="{realm}", nonce="{nonce}", algorithm=MD5, qop="auth"{stale}"#),
            );
            Err(HttpError::unauthorized("unauthorized"))
        }
    }
}

pub(crate) fn authorization(challenge: &str, method: &str, uri: &str, user: &str, password: &str) -> Option<String> {
    let fields = credentials(challenge)?;
    let (realm, nonce) = (field(&fields, "realm")?, field(&fields, "nonce")?);
    let (nc, cnonce) = ("00000001", hex(&random_bytes::<8>()));
    let hash = md5(format!("{user}:{realm}:{password}").as_bytes());
    let response = expected(&hash, nonce, nc, &cnonce, "auth", method, uri);
    let (user, realm, nonce, uri) = (quote(user), quote(realm), quote(nonce), quote(uri));
    Some(format!(
        "Digest username=\"{user}\", realm=\"{realm}\", nonce=\"{nonce}\", uri=\"{uri}\", algorithm=MD5, \
         qop=auth, nc={nc}, cnonce=\"{cnonce}\", response=\"{response}\""
    ))
}

struct Nonces {
    key: [u8; 32],
    started: Instant,
    issued: AtomicU64,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    windows: HashMap<u64, Window>,
    swept: u64,
}

struct Window {
    born: u64,
    top: u64,
    bits: u128,
}

impl Nonces {
    fn new() -> Self {
        Self { key: random_bytes(), started: Instant::now(), issued: AtomicU64::new(0), seen: Mutex::default() }
    }

    fn issue(&self) -> String {
        self.sign(self.started.elapsed().as_secs(), self.issued.fetch_add(1, Ordering::Relaxed))
    }

    fn sign(&self, born: u64, serial: u64) -> String {
        let mut stamp = [0; 16];
        stamp[..8].copy_from_slice(&born.to_be_bytes());
        stamp[8..].copy_from_slice(&serial.to_be_bytes());
        hex(&stamp) + &hex(&hmac(&self.key, &stamp))
    }

    fn accept(&self, nonce: &str, count: u64) -> bool {
        self.accept_at(nonce, count, self.started.elapsed().as_secs())
    }

    fn accept_at(&self, nonce: &str, count: u64, now: u64) -> bool {
        let number = |range| nonce.get(range).and_then(|digits| u64::from_str_radix(digits, 16).ok());
        let (Some(born), Some(serial)) = (number(0..16), number(16..32)) else {
            return false;
        };
        if !same(&self.sign(born, serial), nonce) || born > now || now - born >= LIFETIME {
            return false;
        }
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if now.saturating_sub(seen.swept) >= LIFETIME {
            seen.windows.retain(|_, window| now.saturating_sub(window.born) < LIFETIME);
            seen.swept = now;
        }
        seen.windows.entry(serial).or_insert(Window { born, top: 0, bits: 0 }).admit(count)
    }
}

impl Window {
    fn admit(&mut self, count: u64) -> bool {
        if count > self.top {
            let shift = count - self.top;
            self.bits = if shift >= WINDOW { 1 } else { self.bits << shift | 1 };
            self.top = count;
            return true;
        }
        let behind = self.top - count;
        if behind >= WINDOW || self.bits & 1 << behind != 0 {
            return false;
        }
        self.bits |= 1 << behind;
        true
    }
}

fn credentials(header: &str) -> Option<Vec<(String, String)>> {
    let (scheme, params) = header.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("digest") {
        return None;
    }
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut rest = params;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ',']);
        if rest.is_empty() {
            return Some(fields);
        }
        let (name, tail) = rest.split_once('=')?;
        let name = name.trim_end_matches([' ', '\t']).to_ascii_lowercase();
        if !http::is_token(&name) || field(&fields, &name).is_some() {
            return None;
        }
        let tail = tail.trim_start_matches([' ', '\t']);
        let (value, tail) = match tail.strip_prefix('"') {
            Some(quoted) => unquote(quoted)?,
            None => {
                let end = tail.find([',', ' ', '\t']).unwrap_or(tail.len());
                (tail[..end].to_owned(), &tail[end..])
            }
        };
        rest = tail.trim_start_matches([' ', '\t']);
        if !rest.is_empty() && !rest.starts_with(',') {
            return None;
        }
        fields.push((name, value));
    }
}

fn unquote(text: &str) -> Option<(String, &str)> {
    let mut value = String::new();
    let mut chars = text.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((value, &text[at + 1..])),
            '\\' => value.push(chars.next()?.1),
            _ => value.push(c),
        }
    }
    None
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

fn quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

fn aims_at(uri: &str, req: &Request) -> bool {
    if uri == req.original_url() {
        return true;
    }
    let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
    query == req.query && http::path::normalize(path).is_some_and(|path| path == req.path)
}

fn counter(nc: &str) -> Option<u64> {
    let digits = nc.len() == 8 && nc.bytes().all(|b| b.is_ascii_hexdigit());
    digits.then(|| u64::from_str_radix(nc, 16).ok()).flatten().filter(|&count| count > 0)
}

fn expected(hash: &[u8; 16], nonce: &str, nc: &str, cnonce: &str, qop: &str, method: &str, uri: &str) -> String {
    let target = hex(&md5(format!("{method}:{uri}").as_bytes()));
    hex(&md5(format!("{}:{nonce}:{nc}:{cnonce}:{qop}:{target}", hex(hash)).as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 16];
    for (byte, digits) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
    }
    Some(bytes)
}

fn hmac(key: &[u8], message: &[u8]) -> [u8; 16] {
    let (mut inner, mut outer) = (vec![0x36; 64], vec![0x5C; 64]);
    for (i, byte) in key.iter().enumerate() {
        inner[i] ^= byte;
        outer[i] ^= byte;
    }
    inner.extend_from_slice(message);
    outer.extend_from_slice(&md5(&inner));
    md5(&outer)
}

fn md5(data: &[u8]) -> [u8; 16] {
    let mut state: [u32; 4] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];

    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&(data.len() as u64 * 8).to_le_bytes());

    for block in message.as_chunks::<64>().0 {
        let mut words = [0u32; 16];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }

        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), 7 * i % 16),
            };
            let sum = a.wrapping_add(f).wrapping_add(SINES[i]).wrapping_add(words[g]);
            (a, b, c, d) = (d, b.wrapping_add(sum.rotate_left(SHIFTS[i / 16 * 4 + i % 4])), b, c);
        }
        for (value, add) in state.iter_mut().zip([a, b, c, d]) {
            *value = value.wrapping_add(add);
        }
    }

    let mut digest = [0u8; 16];
    for (bytes, value) in digest.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = value.to_le_bytes();
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpServer, testing::TestClient};

    #[test]
    fn md5_matches_rfc_1321() {
        let long = "1234567890".repeat(8);
        for (input, digest) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            ("abcdefghijklmnopqrstuvwxyz", "c3fcd3d76192e4007dfb496cca67e13b"),
            (long.as_str(), "57edf4a22be3c955ac49da2e2107b67a"),
        ] {
            assert_eq!(hex(&md5(input.as_bytes())), digest, "{input}");
        }
    }

    #[test]
    fn hmac_matches_rfc_2104() {
        assert_eq!(hex(&hmac(&[0x0B; 16], b"Hi There")), "9294727a3638bb1c13f48ef8158bfc9d");
    }

    #[test]
    fn the_response_matches_rfc_2617() {
        let hash = md5(b"Mufasa:testrealm@host.com:Circle Of Life");
        let nonce = "dcd98b7102dd2f0e8b11d0f600bfb0c093";
        let response = expected(&hash, nonce, "00000001", "0a4f113b", "auth", "GET", "/dir/index.html");
        assert_eq!(response, "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn fields_keep_commas_and_escapes_inside_quotes() {
        let fields = credentials(r#"digest username="a\"b",uri="/a, b.txt" , QOP=auth,nc=00000001"#).unwrap();
        assert_eq!(field(&fields, "username"), Some(r#"a"b"#));
        assert_eq!(field(&fields, "uri"), Some("/a, b.txt"));
        assert_eq!(field(&fields, "qop"), Some("auth"));
        assert_eq!(field(&fields, "nc"), Some("00000001"));
        for broken in [r#"Digest uri="/a"#, "Digest nc=1 qop=auth", "Digest nc=1, nc=2", "Digest =1", "Basic YW5u"] {
            assert_eq!(credentials(broken), None, "{broken}");
        }
    }

    #[test]
    fn a_counter_is_taken_once_even_out_of_order() {
        let mut window = Window { born: 0, top: 0, bits: 0 };
        assert!(window.admit(1) && window.admit(3) && window.admit(2));
        assert!(!window.admit(2) && !window.admit(3));
        assert!(window.admit(300));
        assert!(!window.admit(172) && window.admit(173) && !window.admit(173));
    }

    #[test]
    fn a_nonce_is_good_only_from_its_server_and_for_its_lifetime() {
        let nonces = Nonces::new();
        let nonce = nonces.issue();
        assert!(nonces.accept(&nonce, 1) && !nonces.accept(&nonce, 1));
        assert!(!Nonces::new().accept(&nonce, 2));
        let forged = nonces.sign(0, 1)[..32].to_owned() + &nonce[32..];
        assert!(!nonces.accept(&forged, 1));
        assert!(!nonces.accept("é".repeat(32).as_str(), 1));

        let old = nonces.sign(10, 7);
        assert!(nonces.accept_at(&old, 1, 10 + LIFETIME - 1));
        assert!(!nonces.accept_at(&old, 2, 10 + LIFETIME));
        assert!(!nonces.accept_at(&nonces.sign(20, 8), 1, 19));
        assert!(nonces.accept_at(&nonces.sign(600, 9), 1, 609));
        assert_eq!(nonces.seen.lock().unwrap().windows.len(), 1);
    }

    fn client() -> TestClient {
        let mut server = HttpServer::new("127.0.0.1:0");
        let users = DigestAuth::new("Files").user("ann", "secret");
        server.use_middleware("/", digest_auth(users));
        server.get("/files/*path", |req, res| res.text(req.locals.get::<String>("user").unwrap().clone()));
        TestClient::new(server)
    }

    fn nonce(client: &TestClient) -> String {
        let asked = client.get("/files/a").send();
        let challenge = asked.header("www-authenticate").unwrap();
        field(&credentials(challenge).unwrap(), "nonce").unwrap().to_owned()
    }

    fn signed(nonce: &str, uri: &str, nc: &str, password: &str) -> String {
        let hash = md5(format!("ann:Files:{password}").as_bytes());
        let response = expected(&hash, nonce, nc, "c0ffee", "auth", "GET", uri);
        format!(
            "Digest username=\"ann\", realm=\"Files\", nonce=\"{nonce}\", uri=\"{uri}\", qop=auth, nc={nc}, \
             cnonce=\"c0ffee\", response=\"{response}\""
        )
    }

    fn stale(client: &TestClient, path: &str, authorization: &str) -> bool {
        let answer = client.get(path).header("Authorization", authorization).send();
        answer.expect_status(401);
        answer.header("www-authenticate").unwrap().ends_with(r#"qop="auth", stale=true"#)
    }

    #[test]
    fn a_signed_request_counts_once_and_only_for_its_own_path() {
        let client = client();
        let nonce = nonce(&client);
        let first = signed(&nonce, "/files/a", "00000001", "secret");
        let ok = |path: &str, authorization: &str| {
            client.get(path).header("Authorization", authorization).send().text().into_owned()
        };

        assert_eq!(ok("/files/a", &first), "ann");
        assert!(stale(&client, "/files/a", &first));
        assert!(!stale(&client, "/files/b", &signed(&nonce, "/files/a", "00000002", "secret")));
        assert_eq!(ok("/files/a", &signed(&nonce, "/files/a", "00000004", "secret")), "ann");
        assert_eq!(ok("/files/a", &signed(&nonce, "/files/a", "00000003", "secret")), "ann");
        assert!(!stale(&client, "/files/a", &signed(&nonce, "/files/a", "00000005", "guess")));
        assert_eq!(ok("/files/%61", &signed(&nonce, "/files/a", "00000006", "secret")), "ann");
    }

    #[test]
    fn a_nonce_from_before_a_restart_asks_to_sign_again_without_a_new_password() {
        let nonce = nonce(&client());
        assert!(stale(&client(), "/files/a", &signed(&nonce, "/files/a", "00000001", "secret")));
    }

    #[test]
    fn only_the_offered_realm_algorithm_and_qop_are_taken() {
        let client = client();
        let nonce = nonce(&client);
        let header = |nc: &str| signed(&nonce, "/files/a", nc, "secret");
        let changes = [
            header("00000001").replace(r#"realm="Files""#, r#"realm="Other""#),
            header("00000002").replace("qop=auth", "qop=auth-int"),
            header("00000003").replace(", qop=auth", ""),
            header("00000004").replace("qop=auth", "algorithm=SHA-256, qop=auth"),
            header("00000005").replace("nc=00000005", "nc=5"),
            header("00000006").replace("Digest ", "Basic "),
        ];
        for changed in changes {
            assert!(!stale(&client, "/files/a", &changed), "{changed}");
        }
        assert_eq!(client.get("/files/a").header("Authorization", &header("00000007")).send().text(), "ann");
    }

    #[test]
    fn the_test_client_signs_like_a_browser() {
        let challenge = r#"Digest realm="Files", nonce="abc", algorithm=MD5, qop="auth""#;
        let authorization = authorization(challenge, "GET", "/files/a", "ann", "secret").unwrap();
        let fields = credentials(&authorization).unwrap();
        let cnonce = field(&fields, "cnonce").unwrap();
        let hash = md5(b"ann:Files:secret");
        let response = expected(&hash, "abc", "00000001", cnonce, "auth", "GET", "/files/a");
        assert_eq!(field(&fields, "response"), Some(response.as_str()));
        assert_eq!(field(&fields, "uri"), Some("/files/a"));
    }
}
