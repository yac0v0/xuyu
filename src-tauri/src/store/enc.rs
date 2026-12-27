//! 备份加密容器，字节级对齐手机 backup.rs（M9⑩）：
//! - 新写 XUYUENC3：magic + kdf_id(1) + iterations(u32 LE) + salt(16) + base_nonce(12)
//!   + 分块帧 [ct_len u32 LE][ct]；明文块 ≤64KiB，nonce_i = base_nonce 末 4 字节
//!   LE 加 i，AAD = 头部 || i(u64 LE) || final(0/1)。截断/重排/尾随垃圾均拒绝。
//! - 只解密兼容 XUYUENC2（整包，头部作 AAD）与 XUYUENC1（迭代 SHA-256 10 万轮）。
//! - KDF：PBKDF2-HMAC-SHA256 600,000 轮（OWASP 2023），手写 HMAC 零新依赖，
//!   与手机同一取舍（无内存硬度，弱密码仍靠密码强度；kdf_id 已版本化）。
use std::io::{Read, Write};

pub const ENC_MAGIC_V1: &[u8] = b"XUYUENC1";
pub const ENC_MAGIC_V2: &[u8] = b"XUYUENC2";
pub const ENC_MAGIC_V3: &[u8] = b"XUYUENC3";
pub const ENC_CHUNK_PLAIN: usize = 64 * 1024;
const ENC_KDF_ROUNDS_V1: u32 = 100_000;
const KDF_ID_PBKDF2_SHA256: u8 = 1;
pub const ENC_KDF_ITERATIONS: u32 = 600_000;
const ENC_KDF_ITERATIONS_MIN: u32 = 10_000;
const ENC_KDF_ITERATIONS_MAX: u32 = 5_000_000;

pub fn is_encrypted(blob: &[u8]) -> bool {
    blob.starts_with(ENC_MAGIC_V1) || blob.starts_with(ENC_MAGIC_V2) || blob.starts_with(ENC_MAGIC_V3)
}

fn check_password(password: &str) -> Result<&str, String> {
    // 后端强制 ≥6 位（审计 P1-6：不只靠 UI）；trim 与手机同口径。
    let p = password.trim();
    if p.chars().count() < 6 {
        return Err("加密密码至少 6 位".into());
    }
    if p.len() > 1024 {
        return Err("加密密码过长".into());
    }
    Ok(p)
}

fn derive_key_v1(password: &str, salt: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut acc = Sha256::new();
    acc.update(salt);
    acc.update(password.as_bytes());
    let mut key = acc.finalize();
    for _ in 0..ENC_KDF_ROUNDS_V1 {
        let mut h = Sha256::new();
        h.update(key);
        h.update(password.as_bytes());
        key = h.finalize();
    }
    key.into()
}

/// PBKDF2-HMAC-SHA256（RFC 8018），输出 32 字节单块；与手机实现同构。
fn derive_key_pbkdf2(password: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let key = password.as_bytes();
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0u8; 64];
    let mut opad = [0u8; 64];
    for i in 0..64 {
        ipad[i] = key_block[i] ^ 0x36;
        opad[i] = key_block[i] ^ 0x5c;
    }
    let mut inner0 = Sha256::new();
    inner0.update(ipad);
    let mut outer0 = Sha256::new();
    outer0.update(opad);
    let hmac = |parts: &[&[u8]]| -> [u8; 32] {
        let mut inner = inner0.clone();
        for part in parts {
            inner.update(part);
        }
        let mut outer = outer0.clone();
        outer.update(inner.finalize());
        outer.finalize().into()
    };
    let mut u = hmac(&[salt, &1u32.to_be_bytes()]);
    let mut out = u;
    for _ in 1..iterations.max(1) {
        u = hmac(&[&u]);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn header(magic: &[u8], iterations: u32, salt: &[u8; 16], nonce: &[u8; 12]) -> Vec<u8> {
    let mut h = Vec::with_capacity(magic.len() + 1 + 4 + 16 + 12);
    h.extend_from_slice(magic);
    h.push(KDF_ID_PBKDF2_SHA256);
    h.extend_from_slice(&iterations.to_le_bytes());
    h.extend_from_slice(salt);
    h.extend_from_slice(nonce);
    h
}

/// XUYUENC3 流式加密写器：zip 流可直接喂入，内存只驻留一块明文+一块密文。
pub struct EncryptWriter<W: Write> {
    inner: W,
    header: Vec<u8>,
    key: [u8; 32],
    base_nonce: [u8; 12],
    buf: Vec<u8>,
    index: u64,
    written: u64,
}

impl<W: Write> EncryptWriter<W> {
    pub fn new(writer: W, password: &str) -> Result<Self, String> {
        Self::with_iterations(writer, password, ENC_KDF_ITERATIONS)
    }
    pub fn with_iterations(mut writer: W, password: &str, iterations: u32) -> Result<Self, String> {
        use rand::RngCore as _;
        if !(ENC_KDF_ITERATIONS_MIN..=ENC_KDF_ITERATIONS_MAX).contains(&iterations) {
            return Err("KDF 迭代轮数非法，拒绝写出解不开的包".into());
        }
        let password = check_password(password)?;
        let (mut salt, mut base_nonce) = ([0u8; 16], [0u8; 12]);
        rand::rngs::OsRng.fill_bytes(&mut salt);
        rand::rngs::OsRng.fill_bytes(&mut base_nonce);
        let header = header(ENC_MAGIC_V3, iterations, &salt, &base_nonce);
        writer.write_all(&header).map_err(|e| format!("备份写入失败: {e}"))?;
        Ok(Self {
            written: header.len() as u64,
            inner: writer,
            key: derive_key_pbkdf2(password, &salt, iterations),
            header,
            base_nonce,
            buf: Vec::with_capacity(ENC_CHUNK_PLAIN),
            index: 0,
        })
    }
    fn seal(&mut self, plain: &[u8], final_chunk: bool) -> Result<(), String> {
        use aes_gcm::aead::{Aead, KeyInit, Payload};
        use aes_gcm::{Aes256Gcm, Nonce};
        let mut nonce = self.base_nonce;
        let counter = u32::from_le_bytes(nonce[8..].try_into().unwrap()).wrapping_add(self.index as u32);
        nonce[8..].copy_from_slice(&counter.to_le_bytes());
        let mut aad = Vec::with_capacity(self.header.len() + 9);
        aad.extend_from_slice(&self.header);
        aad.extend_from_slice(&self.index.to_le_bytes());
        aad.push(final_chunk as u8);
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|e| e.to_string())?;
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad: &aad })
            .map_err(|_| "备份加密失败".to_string())?;
        self.inner
            .write_all(&(ct.len() as u32).to_le_bytes())
            .and_then(|_| self.inner.write_all(&ct))
            .map_err(|e| format!("备份写入失败: {e}"))?;
        self.written += 4 + ct.len() as u64;
        self.index += 1;
        Ok(())
    }
    pub fn finish(mut self) -> Result<(W, u64), String> {
        let rest = std::mem::take(&mut self.buf);
        self.seal(&rest, true)?;
        self.inner.flush().map_err(|e| format!("备份写入失败: {e}"))?;
        Ok((self.inner, self.written))
    }
}

impl<W: Write> Write for EncryptWriter<W> {
    fn write(&mut self, mut data: &[u8]) -> std::io::Result<usize> {
        let total = data.len();
        while !data.is_empty() {
            let take = (ENC_CHUNK_PLAIN - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == ENC_CHUNK_PLAIN {
                let chunk = std::mem::take(&mut self.buf);
                self.seal(&chunk, false).map_err(std::io::Error::other)?;
            }
        }
        Ok(total)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 流式加密：reader → XUYUENC3 writer，返回密文字节数。
pub fn encrypt_stream<R: Read, W: Write>(mut reader: R, writer: W, password: &str) -> Result<(W, u64), String> {
    let mut enc = EncryptWriter::new(writer, password)?;
    std::io::copy(&mut reader, &mut enc).map_err(|e| format!("备份写入失败: {e}"))?;
    enc.finish()
}

fn parse_header(blob: &[u8], magic: &[u8]) -> Result<(Vec<u8>, u32, [u8; 16], [u8; 12]), String> {
    let header_len = magic.len() + 1 + 4 + 16 + 12;
    if blob.len() < header_len + 16 {
        return Err("加密备份包已损坏（长度不足）".into());
    }
    let header = blob[..header_len].to_vec();
    let kdf_id = header[magic.len()];
    if kdf_id != KDF_ID_PBKDF2_SHA256 {
        return Err(format!("加密备份包 KDF 版本过新（kdf_id={kdf_id}），请升级应用后再导入"));
    }
    let iterations = u32::from_le_bytes(header[magic.len() + 1..magic.len() + 5].try_into().unwrap());
    if !(ENC_KDF_ITERATIONS_MIN..=ENC_KDF_ITERATIONS_MAX).contains(&iterations) {
        return Err("加密备份包 KDF 参数非法，整包已拒绝".into());
    }
    let salt: [u8; 16] = header[magic.len() + 5..magic.len() + 21].try_into().unwrap();
    let nonce: [u8; 12] = header[magic.len() + 21..].try_into().unwrap();
    Ok((header, iterations, salt, nonce))
}

/// 解密整包（v1/v2/v3）；密码错/损坏/篡改均报错，不猜不降级。
pub fn decrypt_blob(blob: &[u8], password: &str) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};
    let password = password.trim();
    if blob.starts_with(ENC_MAGIC_V3) {
        let (header, iterations, salt, base_nonce) = parse_header(blob, ENC_MAGIC_V3)?;
        let key = derive_key_pbkdf2(password, &salt, iterations);
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
        let mut rest = &blob[header.len()..];
        let (mut out, mut index) = (Vec::new(), 0u64);
        loop {
            if rest.len() < 4 {
                return Err("解密失败：备份已截断（缺 final 块）".into());
            }
            let ct_len = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
            if !(16..=ENC_CHUNK_PLAIN + 16).contains(&ct_len) {
                return Err("解密失败：备份分块长度非法，整包已拒绝".into());
            }
            if rest.len() < 4 + ct_len {
                return Err("解密失败：备份已截断".into());
            }
            let (ct, tail) = rest[4..].split_at(ct_len);
            let is_last = tail.is_empty();
            let mut nonce = base_nonce;
            let counter = u32::from_le_bytes(nonce[8..].try_into().unwrap()).wrapping_add(index as u32);
            nonce[8..].copy_from_slice(&counter.to_le_bytes());
            let mut aad = Vec::with_capacity(header.len() + 9);
            aad.extend_from_slice(&header);
            aad.extend_from_slice(&index.to_le_bytes());
            aad.push(is_last as u8);
            let plain = cipher
                .decrypt(Nonce::from_slice(&nonce), Payload { msg: ct, aad: &aad })
                .map_err(|_| "解密失败：密码错误或备份已损坏".to_string())?;
            if !is_last && plain.len() != ENC_CHUNK_PLAIN {
                return Err("解密失败：备份分块不完整，整包已拒绝".into());
            }
            out.extend_from_slice(&plain);
            index += 1;
            if is_last {
                return Ok(out);
            }
            rest = tail;
        }
    }
    if blob.starts_with(ENC_MAGIC_V2) {
        let (header, iterations, salt, nonce) = parse_header(blob, ENC_MAGIC_V2)?;
        let key = derive_key_pbkdf2(password, &salt, iterations);
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
        return cipher
            .decrypt(Nonce::from_slice(&nonce), Payload { msg: &blob[header.len()..], aad: &header })
            .map_err(|_| "解密失败：密码错误或备份已损坏".to_string());
    }
    if !blob.starts_with(ENC_MAGIC_V1) {
        return Err("不是加密备份包".into());
    }
    let body = &blob[ENC_MAGIC_V1.len()..];
    if body.len() < 16 + 12 + 16 {
        return Err("加密备份包已损坏（长度不足）".into());
    }
    let (salt, rest) = body.split_at(16);
    let (nonce, ct) = rest.split_at(12);
    let key = derive_key_v1(password, salt);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| e.to_string())?;
    cipher.decrypt(Nonce::from_slice(nonce), ct).map_err(|_| "解密失败：密码错误或备份已损坏".to_string())
}

/// 导入入口：加密包缺密码明确报错，明文直通。
pub fn open_pack(blob: &[u8], password: Option<&str>) -> Result<Vec<u8>, String> {
    if !is_encrypted(blob) {
        return Ok(blob.to_vec());
    }
    let pwd = password.map(str::trim).filter(|p| !p.is_empty()).ok_or("这是加密备份包，需要密码才能导入")?;
    decrypt_blob(blob, pwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn enc_bytes(plain: &[u8], pwd: &str) -> Vec<u8> {
        // 低迭代只为测试速度，仍在后端允许区间内；生产走 600k 默认。
        let mut w = EncryptWriter::with_iterations(Vec::new(), pwd, ENC_KDF_ITERATIONS_MIN).unwrap();
        w.write_all(plain).unwrap();
        w.finish().unwrap().0
    }

    #[test]
    fn roundtrip_multichunk_and_rejects_tamper() {
        let plain: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let blob = enc_bytes(&plain, "correct-horse");
        assert!(blob.starts_with(ENC_MAGIC_V3));
        assert_eq!(decrypt_blob(&blob, "correct-horse").unwrap(), plain);
        assert!(decrypt_blob(&blob, "wrong-password").is_err());
        assert!(decrypt_blob(&blob[..blob.len() - 10], "correct-horse").is_err(), "截断拒绝");
        let mut tailed = blob.clone(); tailed.push(0);
        assert!(decrypt_blob(&tailed, "correct-horse").is_err(), "尾随垃圾拒绝");
        let mut flipped = blob.clone();
        let mid = flipped.len() / 2; flipped[mid] ^= 1;
        assert!(decrypt_blob(&flipped, "correct-horse").is_err(), "篡改拒绝");
    }

    #[test]
    fn password_and_iterations_enforced_backend() {
        assert!(EncryptWriter::new(Vec::new(), "12345").is_err(), "少于6位后端拒绝");
        assert!(EncryptWriter::with_iterations(Vec::new(), "long-enough", 0).is_err());
        assert!(EncryptWriter::with_iterations(Vec::new(), "long-enough", 9_999).is_err());
        assert!(open_pack(&enc_bytes(b"hello world", "long-enough"), None).is_err());
        assert_eq!(open_pack(b"plain", None).unwrap(), b"plain");
    }

    #[test]
    fn encrypt_stream_roundtrip() {
        let (blob, n) = encrypt_stream(Cursor::new(b"stream-data".to_vec()), Vec::new(), "stream-pass").unwrap();
        assert_eq!(n as usize, blob.len());
        assert_eq!(decrypt_blob(&blob, "stream-pass").unwrap(), b"stream-data");
    }
}
