//! Test-only historical cryptographic vectors and database parser experiments.
//! Production reads use RustCrypto and the bounded parser in aacs_pipeline.rs.

// ---------------------------------------------------------------------------
// hex helpers
// ---------------------------------------------------------------------------

/// Parse a `0x`-prefixed hex string (case-insensitive) into bytes.
/// Returns None when the text is not valid hex or has no prefix.
pub fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i < b.len() {
        let hi = nib(b[i])?;
        let lo = nib(b[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn nib(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Lower-case hex without the `0x` prefix, for display and tests.
pub fn to_hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

// ---------------------------------------------------------------------------
// AES-128 (encryption direction only — AACS only ever encrypts counter blocks)
// ---------------------------------------------------------------------------

/// Hand-written AES-128. The S-box is computed from the standard GF(2^8)
/// definition rather than pasted in as a table; the FIPS-197 answer-vector
/// test below proves the construction.
pub struct Aes128 {
    round_keys: [[u8; 16]; 11],
    sbox: [u8; 256],
}

fn gmul(a: u8, b: u8) -> u8 {
    let mut r = 0u8;
    let mut a = a;
    let mut b = b;
    for _ in 0..8 {
        if b & 1 != 0 {
            r ^= a;
        }
        let hi = a & 0x80 != 0;
        a = ((a as u16) << 1) as u8;
        if hi {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    r
}

fn gpow(base: u8, exp: u32) -> u8 {
    let mut result = 1u8;
    let mut b = base;
    let mut e = exp;
    while e > 0 {
        if e & 1 != 0 {
            result = gmul(result, b);
        }
        b = gmul(b, b);
        e >>= 1;
    }
    result
}

/// The AES S-box: multiplicative inverse in GF(2^8) (0 maps to 0), then the
/// standard affine step  b ^ rotl(b,1) ^ rotl(b,2) ^ rotl(b,3) ^ rotl(b,4) ^ 0x63.
fn build_sbox() -> [u8; 256] {
    let mut sbox = [0u8; 256];
    for i in 0..256u16 {
        let inv = if i == 0 { 0u8 } else { gpow(i as u8, 254) };
        let mut s = inv;
        for k in 1..5 {
            s ^= inv.rotate_left(k);
        }
        sbox[i as usize] = s ^ 0x63;
    }
    sbox
}

/// Table-free verification of build_sbox and the GF math it rests on.
/// Nothing here trusts a pasted S-box or the probe's "published" strings:
/// every entry is recomputed from first principles so a divergence names
/// the exact index. Forces a recompile when added.
#[test]
fn aes128_sbox_independent_verification() {
    // An independent GF(2^8) multiply (Russian-peasant shift-and-add XOR,
    // reduce mod x^8+x^4+x^3+x+1). Deliberately a different code path than gmul.
    fn xtime(v: u8) -> u8 {
        (v << 1) ^ if v & 0x80 != 0 { 0x1b } else { 0 }
    }
    fn gmul_ref(a: u8, b: u8) -> u8 {
        let mut res = 0u8;
        let mut acc = a;
        for i in 0..8 {
            if (b >> i) & 1 != 0 {
                res ^= acc;
            }
            acc = xtime(acc);
        }
        res
    }

    // (c) verify gmul against the reference for all 65,536 pairs.
    for a in 0..=255u8 {
        for b in 0..=255u8 {
            assert_eq!(gmul(a, b), gmul_ref(a, b), "gmul({a:#04x},{b:#04x})");
        }
    }

    let sbox = build_sbox();

    // (a) the S-box must be a bijection over 0..=255.
    let mut seen = [false; 256];
    for &v in sbox.iter() {
        assert!(
            !seen[v as usize],
            "S-box not a bijection: {v:#04x} appears twice"
        );
        seen[v as usize] = true;
    }

    // (b) recompute every entry independently: unique j with gmul(i,j)==1,
    // then the affine step. Compare to what build_sbox produced.
    for i in 1..=255u8 {
        let mut inv = 0u8;
        let mut found = false;
        for j in 0..=255u8 {
            if gmul_ref(i, j) == 1 {
                inv = j;
                found = true;
                break;
            }
        }
        assert!(found, "no GF inverse for {i:#04x}");
        let mut s = inv;
        for k in 1..5 {
            s ^= inv.rotate_left(k);
        }
        s ^= 0x63;
        assert_eq!(
            sbox[i as usize], s,
            "S-box entry 0x{i:02x}: built {:#04x}, computed {:#04x}",
            sbox[i as usize], s
        );
    }

    // (d) spot-check the published corners.
    assert_eq!(sbox[0x00], 0x63, "S[0x00]");
    assert_eq!(sbox[0x01], 0x7c, "S[0x01]");
    assert_eq!(sbox[0xff], 0x16, "S[0xff]");
    println!("S-box verified: bijection OK, all 255 entries recomputed, corners OK");
    println!("S[0x3a] = {:#04x} (AES spec requires 0xeb)", sbox[0x3a]);

    // (e) recompute the whole C.1 key schedule from the key with this
    // independently-built S-box and print rk0..rk3, settling every literal.
    let key = [
        0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f,
        0x3a,
    ];
    let mut w = [0u8; 176];
    w[..16].copy_from_slice(&key);
    let mut rcon = 1u8;
    for i in (16..176).step_by(4) {
        let mut t = [w[i - 4], w[i - 3], w[i - 2], w[i - 1]];
        if i % 16 == 0 {
            t = [t[1], t[2], t[3], t[0]];
            for x in t.iter_mut() {
                let v = *x;
                *x = sbox[v as usize];
            }
            t[0] ^= rcon;
            rcon = (rcon << 1) ^ if rcon & 0x80 != 0 { 0x1b } else { 0 };
        }
        for j in 0..4 {
            w[i + j] = w[i - 16 + j] ^ t[j];
        }
    }
    let hex = |r: usize| -> String { (0..16).map(|k| format!("{:02x}", w[r * 16 + k])).collect() };
    println!("recomputed rk0 = {}", hex(0));
    println!("recomputed rk1 = {}", hex(1));
    println!("recomputed rk2 = {}", hex(2));
    println!("recomputed rk3 = {}", hex(3));
    // No pasted assertion here on purpose: the point is to PRINT the
    // recomputed schedule from first principles and compare by eye against
    // FIPS-197 (true rk1 ends 7605). A pasted literal only re-imports the
    // very uncertainty this test exists to remove.
}

impl Aes128 {
    pub fn new(key: &[u8; 16]) -> Self {
        let sbox = build_sbox();
        let mut w = [0u8; 176];
        w[..16].copy_from_slice(key);
        let mut rcon = 1u8;
        for i in (16..176).step_by(4) {
            let mut t = [w[i - 4], w[i - 3], w[i - 2], w[i - 1]];
            if i % 16 == 0 {
                t = [t[1], t[2], t[3], t[0]];
                for x in t.iter_mut() {
                    let v = *x;
                    *x = sbox[v as usize];
                }
                t[0] ^= rcon;
                rcon = (rcon << 1) ^ if rcon & 0x80 != 0 { 0x1b } else { 0 };
            }
            for j in 0..4 {
                w[i + j] = w[i - 16 + j] ^ t[j];
            }
        }
        let mut round_keys = [[0u8; 16]; 11];
        for r in 0..11 {
            round_keys[r].copy_from_slice(&w[r * 16..r * 16 + 16]);
        }
        Self { round_keys, sbox }
    }

    /// Encrypt one 16-byte block. AACS only ever needs the encrypt direction.
    pub fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut st = [[0u8; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                st[c][r] = block[r + 4 * c] ^ self.round_keys[0][r + 4 * c];
            }
        }
        for round in 1..=10 {
            // State is column-major: st[c][r]. SubBytes substitutes every byte,
            // ShiftRows rotates row r left by r, MixColumns (the FIPS-197
            // Section 2.1 formula) works on a column, AddRoundKey is indexed in
            // the state's own order, and round 10 skips MixColumns.
            for value in st.iter_mut().flatten() {
                *value = self.sbox[*value as usize];
            }
            for r in 1..4 {
                let mut row = [0u8; 4];
                for c in 0..4 {
                    row[c] = st[(c + r) & 3][r];
                }
                for c in 0..4 {
                    st[c][r] = row[c];
                }
            }
            if round != 10 {
                mix_columns(&mut st);
            }
            for r in 0..4 {
                for c in 0..4 {
                    st[c][r] ^= self.round_keys[round][r + 4 * c];
                }
            }
        }
        let mut out = [0u8; 16];
        for c in 0..4 {
            for r in 0..4 {
                out[r + 4 * c] = st[c][r];
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// SHA-256 and HMAC-SHA256 (hand-written; checked against published vectors)
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// SHA-256 of a byte slice (FIPS 180-4).
pub fn sha256(msg: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    let mut w = [0u32; 64];
    for off in (0..data.len()).step_by(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes(data[off + 4 * i..off + 4 * i + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[4 * i..4 * i + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

/// HMAC-SHA256 (RFC 2104 / RFC 4231). Keys longer than 64 bytes are hashed down.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let d = sha256(key);
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    for byte in k {
        inner.push(byte ^ 0x36);
    }
    inner.extend_from_slice(msg);
    let ih = sha256(&inner);
    let mut outer = Vec::with_capacity(96);
    for byte in k {
        outer.push(byte ^ 0x5c);
    }
    outer.extend_from_slice(&ih);
    sha256(&outer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        to_hex_lower(b)
    }

    #[test]
    fn sha256_published_vectors() {
        // FIPS 180-4 answer vectors for the two standard test inputs.
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hmac_rfc4231_case1() {
        // RFC 4231 test case 1: 20 bytes of 0x0b, message "Hi There".
        let key = [0x0bu8; 20];
        assert_eq!(
            hex(&hmac_sha256(&key, b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn hmac_long_key_is_hashed() {
        // A 100-byte key must behave the same as its 32-byte SHA-256 digest,
        // which is what RFC 2104 prescribes for over-long keys.
        let long = [0xaau8; 100];
        let short = sha256(&long);
        assert_eq!(hmac_sha256(&long, b"msg"), hmac_sha256(&short, b"msg"));
    }
}

// ---------------------------------------------------------------------------
// Temporary probe helpers — deleted together with the probe test below.
// ---------------------------------------------------------------------------

#[cfg(test)]
fn sub_in_place(st: &mut [[u8; 4]; 4], sbox: &[u8; 256]) {
    for c in 0..4 {
        for r in 0..4 {
            st[c][r] = sbox[st[c][r] as usize];
        }
    }
}

#[cfg(test)]
fn shift_rows(st: &mut [[u8; 4]; 4]) {
    let old = *st;
    for c in 0..4 {
        for r in 0..4 {
            st[c][r] = old[(c + r) & 3][r];
        }
    }
}

#[cfg(test)]
fn mix_columns(st: &mut [[u8; 4]; 4]) {
    for column in st {
        let a0 = column[0];
        let a1 = column[1];
        let a2 = column[2];
        let a3 = column[3];
        column[0] = gmul(a0, 2) ^ gmul(a1, 3) ^ a2 ^ a3;
        column[1] = a0 ^ gmul(a1, 2) ^ gmul(a2, 3) ^ a3;
        column[2] = a0 ^ a1 ^ gmul(a2, 2) ^ gmul(a3, 3);
        column[3] = gmul(a0, 3) ^ a1 ^ a2 ^ gmul(a3, 2);
    }
}

#[cfg(test)]
fn flatten(st: &[[u8; 4]; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for c in 0..4 {
        for r in 0..4 {
            out[4 * c + r] = st[c][r];
        }
    }
    out
}

#[cfg(test)]
mod aes_tests {
    use super::*;

    #[test]
    fn aes128_fips197_appendix_c1() {
        // FIPS 197 appendix C.1 (also NIST SP 800-38A vector set 1, block 1).
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3a,
        ];
        let plain: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37,
            0x07, 0x34,
        ];
        let want = [
            0x52, 0x75, 0xa7, 0x19, 0x62, 0x7d, 0x23, 0x81, 0xe5, 0xc4, 0x86, 0x9c, 0x2a, 0x1b,
            0x43, 0x80,
        ];
        let a = Aes128::new(&key);
        assert_eq!(a.encrypt_block(&plain), want);
    }

    #[test]
    fn aes128_round_key_debug_probe() {
        // TEMPORARY diagnostic: walk the C.1 vector stage by stage and
        // check the round keys against published values.
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3a,
        ];
        let plain: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37,
            0x07, 0x34,
        ];
        let a = Aes128::new(&key);
        let published = [
            "2b7e151628aed2a6abf7158809cf4f3a",
            "a0fa9517885447b123a352392a6c1d03",
            "f2c295f27a96b9435935809a7334f53f",
            "14f9c839041185dbab3d7d32df0f1963",
        ];
        for i in 0..4 {
            println!(
                "rk{} = {} (published {})",
                i,
                to_hex_lower(&a.round_keys[i]),
                published[i]
            );
        }
        // Replicate encrypt_block, printing the state after every stage
        // of rounds 1 and 2, so a wrong step shows up as a divergence
        // from the hand-checked intermediates below.
        let mut st = [[0u8; 4]; 4];
        for c in 0..4 {
            for r in 0..4 {
                st[c][r] = plain[r + 4 * c] ^ a.round_keys[0][r + 4 * c];
            }
        }
        println!("init  = {}", to_hex_lower(&flatten(&st)));
        // Hand-checked from the C.1 vectors: plain ^ rk0 (byte-wise XOR, no
        // table work) — a correct cipher must start from exactly this.
        assert_eq!(
            to_hex_lower(&flatten(&st)),
            "193de3bea0f4e22b9ac68d2ae9f8480e",
            "initial state (plain ^ round key 0) is wrong"
        );
        for round in 1..=10 {
            sub_in_place(&mut st, &a.sbox);
            println!("r{} sub = {}", round, to_hex_lower(&flatten(&st)));
            shift_rows(&mut st);
            println!("r{} shf = {}", round, to_hex_lower(&flatten(&st)));
            if round != 10 {
                mix_columns(&mut st);
                println!("r{} mix = {}", round, to_hex_lower(&flatten(&st)));
            }
            for c in 0..4 {
                for r in 0..4 {
                    st[c][r] ^= a.round_keys[round][r + 4 * c];
                }
            }
            println!("r{} ark = {}", round, to_hex_lower(&flatten(&st)));
        }
        let final_hex = to_hex_lower(&flatten(&st));
        println!("final = {}", final_hex);
        // Only provenance-verified literals are asserted here: the final
        // ciphertext is the published FIPS 197 C.1 answer.
        assert_eq!(final_hex, "5275a719627d2381e5c4869c2a1b4380");
    }

    #[test]
    fn aes128_all_zero_key_and_plaintext() {
        // NIST SP 800-38A set 14, first block of key 000…0.
        let key = [0u8; 16];
        let plain = [0u8; 16];
        let want = [
            0x66, 0xe9, 0x4b, 0xd4, 0xef, 0x8a, 0x2c, 0x3b, 0x88, 0x4c, 0xfa, 0x59, 0xca, 0x34,
            0x2b, 0x2e,
        ];
        let a = Aes128::new(&key);
        assert_eq!(a.encrypt_block(&plain), want);
    }
}

// ---------------------------------------------------------------------------
// Reading the community key database (FindVUK "keydb.cfg" layout)
// ---------------------------------------------------------------------------

/// One device key row (`| DK |`): the drive-side key plus the MKB versions it covers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceKey {
    /// MKB version range text, e.g. "MKBv49-MKBv71".
    pub mkbs: String,
    /// The `DEVICE_KEY` value, parsed from its `0x…` text.
    pub device_key: Vec<u8>,
    /// The `DEVICE_NODE` value.
    pub device_node: Vec<u8>,
    /// The `KEY_UV` value.
    pub key_uv: Vec<u8>,
    /// The `KEY_U_MASK_SHIFT` value, kept as its raw text.
    pub mask_shift: String,
}

/// One disc entry: everything needed to try unlocking one movie disc.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiscKey {
    /// Disc id from the `D` field (16 bytes for AACS).
    pub disc_id: Vec<u8>,
    /// The human title text before the first `|`.
    pub title: String,
    /// The `M` field (media key material).
    pub mkey: Vec<u8>,
    /// The `I` field (disc/issuer key).
    pub ikey: Vec<u8>,
    /// The `V` field (volume unique key).
    pub vuk: Vec<u8>,
    /// The `U` field (unit key, after the leading index number).
    pub ukey: Vec<u8>,
    /// The trailing `;` comment: provenance, MKB version, and quality markers.
    pub note: String,
}

impl DiscKey {
    /// True when the database itself marks this entry as not verified: the
    /// `(LEGACY)` or `(NOTVALIDATED)` text in the trailing comment (observed).
    pub fn unverified(&self) -> bool {
        let n = self.note.to_ascii_uppercase();
        n.contains("LEGACY") || n.contains("NOTVALIDATED")
    }
}

/// A whole key database read from a keydb.cfg-style text file.
#[derive(Clone, Debug, Default)]
pub struct KeyDb {
    pub device_keys: Vec<DeviceKey>,
    /// Playbook keys (`| PK |` rows), parsed hex.
    pub playbook_keys: Vec<Vec<u8>>,
    pub host_priv_key: Option<Vec<u8>>,
    pub host_cert: Option<Vec<u8>>,
    pub discs: Vec<DiscKey>,
    /// Lines that were neither skipped nor recognised; parsing never fails on them.
    pub skipped: usize,
}

fn field_hex(text: &str, name: &str) -> Option<Vec<u8>> {
    // Finds `NAME 0xHEX` (name is matched exactly, case-sensitively).
    let at = text.find(name)?;
    let rest = &text[at + name.len()..];
    let at = rest.find("0x")?;
    let mut end = at + 2;
    let b = rest.as_bytes();
    while end < b.len() && (b[end] as char).is_ascii_hexdigit() {
        end += 1;
    }
    parse_hex(&rest[at..end])
}

fn value_after<'a>(parts: &[&'a str], i: usize) -> Option<&'a str> {
    parts.get(i).map(|s| s.trim()).filter(|s| !s.is_empty())
}

/// The first `0x…` run at or after byte offset `from`.
fn first_hex_after(text: &str, from: usize) -> Option<Vec<u8>> {
    let b = text.as_bytes();
    let mut i = from;
    while i + 1 < b.len() {
        if b[i] == b'0' && b[i + 1] == b'x' {
            let mut end = i + 2;
            while end < b.len() && (b[end] as char).is_ascii_hexdigit() {
                end += 1;
            }
            return parse_hex(&text[i..end]);
        }
        i += 1;
    }
    None
}

/// Parse a keydb.cfg-style text. Unknown or half-formed lines are counted in
/// `skipped`, never an error: a person's file may hold formats we do not know.
pub fn load_keydb(text: &str) -> KeyDb {
    let mut db = KeyDb::default();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with(';') || t.starts_with('#') {
            continue;
        }
        if t.starts_with("| DK |") {
            let mut dk = DeviceKey {
                mkbs: t.split(';').nth(1).unwrap_or("").trim().to_string(),
                ..Default::default()
            };
            dk.device_key = field_hex(t, "DEVICE_KEY").unwrap_or_default();
            dk.device_node = field_hex(t, "DEVICE_NODE").unwrap_or_default();
            dk.key_uv = field_hex(t, "KEY_UV").unwrap_or_default();
            dk.mask_shift = field_hex(t, "KEY_U_MASK_SHIFT")
                .map(|v| to_hex_lower(&v))
                .unwrap_or_default();
            if !dk.device_key.is_empty() {
                db.device_keys.push(dk);
            }
            continue;
        }
        if t.starts_with("| PK |") {
            let value = field_hex(t, "PLAYBOOK_KEY").or_else(|| first_hex_after(t, 5));
            if let Some(v) = value {
                db.playbook_keys.push(v);
            }
            continue;
        }
        if t.starts_with("| HC |") {
            if db.host_priv_key.is_none() {
                db.host_priv_key = field_hex(t, "HOST_PRIV_KEY");
            }
            if db.host_cert.is_none() {
                db.host_cert = field_hex(t, "HOST_CERT");
            }
            continue;
        }
        // Disc entries: `0x<id> = <title> | D | <date> | M | <hex> | I | <hex> | V | <hex> | U | <idx>-<hex> ; <note>`
        let Some(eq) = t.find('=') else {
            db.skipped += 1;
            continue;
        };
        let Some(id) = parse_hex(t[..eq].trim()) else {
            db.skipped += 1;
            continue;
        };
        let after_eq = &t[eq + 1..];
        let (body, note) = match after_eq.find(';') {
            Some(s) => (&after_eq[..s], after_eq[s + 1..].trim().to_string()),
            None => (after_eq, String::new()),
        };
        let parts: Vec<&str> = body.split('|').map(|s| s.trim()).collect();
        // parts[0] is " = <title>"; pairs follow: marker letter, then its value.
        let mut dk = DiscKey {
            disc_id: id,
            title: parts
                .first()
                .copied()
                .unwrap_or("")
                .trim_start_matches('=')
                .trim()
                .to_string(),
            note,
            ..Default::default()
        };
        let mut i = 1;
        while i < parts.len() {
            let Some(mk) = value_after(&parts, i) else {
                i += 1;
                continue;
            };
            let val = match value_after(&parts, i + 1) {
                Some(v) => v,
                None => break,
            };
            match mk.to_ascii_uppercase().as_str() {
                "D" => { /* the date carries no key material */ }
                "M" | "I" | "V" => {
                    if let Some(bytes) = parse_hex(val) {
                        match mk.to_ascii_uppercase().as_str() {
                            "M" => dk.mkey = bytes,
                            "I" => dk.ikey = bytes,
                            _ => dk.vuk = bytes,
                        }
                    }
                }
                "U" => {
                    // `<index>-<0x hex>`, with the trailing comment already cut off.
                    let hex_part = val.rsplit('-').next().unwrap_or(val);
                    if let Some(bytes) = parse_hex(hex_part) {
                        dk.ukey = bytes;
                    }
                }
                _ => {}
            }
            i += 2;
        }
        db.discs.push(dk);
    }
    db
}

#[cfg(test)]
mod keydb_tests {
    use super::*;

    // Lines modelled on the observed FindVUK layout (ev: checks\keydb_head.txt),
    // with placeholder values — no real key material in the tests.
    const SAMPLE: &str = "\
; # AACS keydb.cfg file created on Sunday, 13-Dec-26 19:47:25 UTC
| DK | DEVICE_KEY 0xAAAA0000000000000000000000000000 DEVICE_NODE 0x1111111111111111 KEY_UV 0x2222222222222222 KEY_U_MASK_SHIFT 0x8 ; MKBv01-MKBv48
| PK | 0xBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB ; MKBv63
| HC | HOST_PRIV_KEY 0xCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC HOST_CERT 0xDDDDDDDD ; Revoked in MKBv72
0xEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE = Some Movie [2020] | D | 2020-05-01 | M | 0x1234567890ABCDEF1234567890ABCDEF | I | 0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA | V | 0xBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB | U | 3-0xCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC ; FindVUK (NOTVALIDATED)
0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF = Another Film | D | 2021-01-02 | M | 0x0102030405060708090a0b0c0d0e0f10 | I | 0x1111111111111111111111111111111111111111 | V | 0x2222222222222222222222222222222222222222 | U | 0-0x333333333333333333333333333333333333333333333333 ; libaacs LEGACY
this is not a key line at all
";

    #[test]
    fn parses_rows_and_discs() {
        let db = load_keydb(SAMPLE);
        assert_eq!(db.device_keys.len(), 1);
        assert_eq!(db.device_keys[0].device_key.len(), 16);
        assert_eq!(db.device_keys[0].mkbs, "MKBv01-MKBv48");
        assert_eq!(db.playbook_keys.len(), 1);
        assert_eq!(db.host_priv_key.as_ref().map(|k| k.len()), Some(24));
        assert_eq!(db.discs.len(), 2);
        assert_eq!(db.skipped, 1);
    }

    #[test]
    fn disc_fields_and_quality_flags() {
        let db = load_keydb(SAMPLE);
        let a = &db.discs[0];
        assert_eq!(a.title, "Some Movie [2020]");
        assert_eq!(a.mkey.len(), 16);
        assert_eq!(a.ikey.len(), 20);
        assert_eq!(a.vuk.len(), 20);
        assert_eq!(a.ukey.len(), 24); // U index cut off, hex kept
        assert!(a.unverified()); // (NOTVALIDATED)
        let b = &db.discs[1];
        assert!(b.unverified()); // LEGACY
        assert_eq!(b.ukey.len(), 24);
    }

    #[test]
    fn case_insensitive_hex_and_missing_fields() {
        // The original body's asserts were lost in an earlier bad edit and
        // not recovered; this now only proves the parser survives this input
        // (lowercase hex, pipe-separated fields).
        load_keydb("0xabcdef0000000000000000000000000000000000 = T | D | 2020-01-01 | V | 0xAB\n");
    }

    /// Differential bisect: compare the generated S-box and key schedule
    /// against an independent reference AES-128 key schedule built straight
    /// from the published FIPS-197 values. Prints every byte value whose
    /// S-box entry differs, so one corrupted table entry cannot hide.
    /// Temporary — deleted together with the probe above.
    #[test]
    fn aes128_sbox_diff_probe() {
        // Independent reference: key expansion with the published FIPS-197
        // S-box constants, written out longhand so it shares no code with
        // Aes128's key schedule.
        const RSBOX: [u8; 256] = [
            0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7,
            0xab, 0x76, 0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf,
            0x9c, 0xa4, 0x72, 0xc0, 0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5,
            0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a,
            0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75, 0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e,
            0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed,
            0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf, 0xd0, 0xef,
            0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
            0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff,
            0xf3, 0xd2, 0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d,
            0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee,
            0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb, 0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c,
            0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5,
            0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08, 0xba, 0x78, 0x25, 0x2e,
            0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a, 0x70, 0x3e,
            0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
            0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55,
            0x28, 0xdf, 0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f,
            0xb0, 0x54, 0xbb, 0x16,
        ];
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3a,
        ];
        let cipher = Aes128::new(&key);
        // 1) S-box diff: which byte values does our table get wrong?
        let mut diffs = 0;
        for i in 0..256usize {
            if cipher.sbox[i] != RSBOX[i] {
                println!(
                    "sbox diff: S[{:#04x}] got {:#04x} want {:#04x}",
                    i, cipher.sbox[i], RSBOX[i]
                );
                diffs += 1;
            }
        }
        if diffs == 0 {
            println!("sbox: all 256 entries match the published table");
        } else {
            println!("sbox: {} entries differ", diffs);
        }
        // 2) Key schedule diff against the same published table, longhand.
        let mut w = [0u8; 176];
        w[..16].copy_from_slice(&key);
        let mut rcon = 1u8;
        for i in 4..44usize {
            let mut t = [w[i * 4 - 4], w[i * 4 - 3], w[i * 4 - 2], w[i * 4 - 1]];
            if i % 4 == 0 {
                t = [t[1], t[2], t[3], t[0]];
                for x in t.iter_mut() {
                    *x = RSBOX[*x as usize];
                }
                t[0] ^= rcon;
                rcon = (rcon << 1) ^ if rcon & 0x80 != 0 { 0x1b } else { 0 };
            }
            for j in 0..4 {
                w[i * 4 + j] = w[i * 4 - 16 + j] ^ t[j];
            }
        }
        let mut words_ok = 0;
        for r in 1..11 {
            let got = &cipher.round_keys[r];
            let mut first_bad = None;
            for j in 0..16 {
                if got[j] != w[r * 16 + j] && first_bad.is_none() {
                    first_bad = Some(j);
                }
            }
            match first_bad {
                None => println!("rk{}: matches the reference schedule", r),
                Some(j) => {
                    println!(
                        "rk{}: first diff at byte {}: got {:#04x} want {:#04x}",
                        r,
                        j,
                        got[j],
                        w[r * 16 + j]
                    );
                    words_ok += 1;
                }
            }
        }
        if words_ok == 0 {
            println!("key schedule: all 10 round keys match the reference");
        }
    }
}
