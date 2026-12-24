//! AES-256-GCM envelope for upstream OAuth secrets (DESIGN.md §4).
#![forbid(unsafe_code)]
use std::fmt;
use std::path::Path;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use zeroize::Zeroizing;
use crate::oauth::base64url_encode;
use crate::security::sha256_hex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field { ClientSecret, AccessToken, RefreshToken, CodeVerifier }
impl Field {
    fn as_str(self) -> &'static str {
        match self { Field::ClientSecret=>"client_secret", Field::AccessToken=>"access_token",
            Field::RefreshToken=>"refresh_token", Field::CodeVerifier=>"code_verifier" }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CryptoError;
impl fmt::Display for CryptoError {
    fn fmt(&self, f:&mut fmt::Formatter<'_>)->fmt::Result{ write!(f,"upstream oauth crypto error") }
}
impl std::error::Error for CryptoError {}
type R<T>=Result<T,CryptoError>;

pub struct SecretBox { key: Zeroizing<[u8;32]>, key_id: String }
impl fmt::Debug for SecretBox {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{
        f.debug_struct("SecretBox").field("key_id",&self.key_id).field("key",&"[redacted]").finish()
    }
}
fn b64url_decode(s:&str)->R<Vec<u8>>{
    if s.is_empty()||s.contains('='){return Err(CryptoError)}
    let mut buf=0u32; let mut bits=0u8; let mut out=Vec::new();
    for b in s.bytes(){
        let v=match b{ b'A'..=b'Z'=>(b-b'A') as u32, b'a'..=b'z'=>(b-b'a'+26) as u32,
            b'0'..=b'9'=>(b-b'0'+52) as u32, b'-'=>62, b'_'=>63, _=>return Err(CryptoError)};
        buf=(buf<<6)|v; bits+=6;
        if bits>=8{ bits-=8; out.push((buf>>bits) as u8); }
    }
    if bits>=6 {return Err(CryptoError)}
    // reject non-canonical trailing bits
    if bits>0 && (buf & ((1u32<<bits)-1))!=0 {return Err(CryptoError)}
    Ok(out)
}
fn random_bytes<const N:usize>()->R<[u8;N]>{
    let mut b=[0u8;N];
    getrandom::fill(&mut b).map_err(|_|CryptoError)?;
    Ok(b)
}
impl SecretBox {
    pub fn from_key_bytes(key:[u8;32])->Self{
        let key_id=sha256_hex(&key)[..8].to_string();
        Self{key:Zeroizing::new(key),key_id}
    }
    fn from_b64(s:&str)->R<Self>{
        let v=b64url_decode(s.trim())?;
        let k:[u8;32]=v.try_into().map_err(|_|CryptoError)?;
        Ok(Self::from_key_bytes(k))
    }
    /// Env OMNIGATE_UPSTREAM_OAUTH_KEY wins; else file
    /// OMNIGATE_UPSTREAM_OAUTH_KEY_FILE or <dir>/upstream-oauth.key (must be 0600).
    /// Missing key => Ok(None), never auto-generate.
    pub fn load(omnigate_dir:&Path)->R<Option<Self>>{ Self::load_inner(omnigate_dir,true) }
    fn load_inner(omnigate_dir:&Path,use_env:bool)->R<Option<Self>>{
        if use_env && let Ok(v)=std::env::var("OMNIGATE_UPSTREAM_OAUTH_KEY"){
            if !v.trim().is_empty(){ return Ok(Some(Self::from_b64(&v)?)); }
        }
        let path=if use_env{std::env::var("OMNIGATE_UPSTREAM_OAUTH_KEY_FILE")}else{Err(std::env::VarError::NotPresent)}
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| omnigate_dir.join("upstream-oauth.key"));
        if !path.exists(){ return Ok(None); }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode=std::fs::metadata(&path).map_err(|_|CryptoError)?.permissions().mode()&0o777;
            if mode!=0o600{ return Err(CryptoError); }
        }
        let s=std::fs::read_to_string(&path).map_err(|_|CryptoError)?;
        Ok(Some(Self::from_b64(&s)?))
    }
    fn aad(server_id:&str,field:Field)->Vec<u8>{
        format!("omnigate-upstream-oauth:v1:{server_id}:{}",field.as_str()).into_bytes()
    }
    pub fn encrypt(&self,server_id:&str,field:Field,plaintext:&str)->R<String>{
        self.encrypt_with_nonce(server_id,field,plaintext,random_bytes::<12>()?)
    }
    fn encrypt_with_nonce(&self,server_id:&str,field:Field,plaintext:&str,nonce:[u8;12])->R<String>{
        let cipher=Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&*self.key));
        let ct=cipher.encrypt(Nonce::from_slice(&nonce),
            Payload{msg:plaintext.as_bytes(),aad:&Self::aad(server_id,field)})
            .map_err(|_|CryptoError)?;
        Ok(format!("v1.{}.{}.{}",self.key_id,base64url_encode(&nonce),base64url_encode(&ct)))
    }
    pub fn decrypt(&self,server_id:&str,field:Field,envelope:&str)->R<Zeroizing<String>>{
        let p:Vec<&str>=envelope.split('.').collect();
        if p.len()!=4||p[0]!="v1"||p[1]!=self.key_id{return Err(CryptoError)}
        let nonce=b64url_decode(p[2])?; let ct=b64url_decode(p[3])?;
        if nonce.len()!=12{return Err(CryptoError)}
        let cipher=Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&*self.key));
        let pt=cipher.decrypt(Nonce::from_slice(&nonce),
            Payload{msg:&ct,aad:&Self::aad(server_id,field)}).map_err(|_|CryptoError)?;
        Ok(Zeroizing::new(String::from_utf8(pt).map_err(|_|CryptoError)?))
    }
}
impl SecretBox {
    /// Explicit creation on first connect only (DESIGN.md §4.2): load if present,
    /// else create key file O_EXCL 0600. Caller must fail closed first when
    /// encrypted rows exist but no key is loadable.
    pub fn load_or_create(omnigate_dir:&Path)->R<Self>{
        if let Some(b)=Self::load(omnigate_dir)?{ return Ok(b); }
        if std::env::var("OMNIGATE_UPSTREAM_OAUTH_KEY").map(|v|!v.trim().is_empty()).unwrap_or(false){
            return Err(CryptoError);
        }
        let path=std::env::var("OMNIGATE_UPSTREAM_OAUTH_KEY_FILE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| omnigate_dir.join("upstream-oauth.key"));
        let key=random_bytes::<32>()?;
        let encoded=base64url_encode(&key);
        std::fs::create_dir_all(omnigate_dir).map_err(|_|CryptoError)?;
        let mut opts=std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        { use std::os::unix::fs::OpenOptionsExt; opts.mode(0o600); }
        use std::io::Write;
        let mut f=opts.open(&path).map_err(|_|CryptoError)?;
        f.write_all(encoded.as_bytes()).map_err(|_|CryptoError)?;
        f.write_all(b"\n").map_err(|_|CryptoError)?;
        Ok(Self::from_key_bytes(key))
    }
}
pub fn generate_code_verifier()->R<String>{ Ok(base64url_encode(&random_bytes::<32>()?)) }
pub fn generate_state()->R<String>{ Ok(base64url_encode(&random_bytes::<32>()?)) }
pub fn state_hash(state:&str)->String{ sha256_hex(state.as_bytes()) }

#[cfg(test)]
mod tests{
    use super::*;
    use std::collections::HashSet;
    fn bx()->SecretBox{SecretBox::from_key_bytes([7u8;32])}
    #[test] fn roundtrip_all_fields(){
        for f in [Field::ClientSecret,Field::AccessToken,Field::RefreshToken,Field::CodeVerifier]{
            let e=bx().encrypt("figma",f,"s3cr3t-value").unwrap();
            assert!(e.starts_with("v1.")); assert!(!e.contains("s3cr3t"));
            assert_eq!(&*bx().decrypt("figma",f,&e).unwrap(),"s3cr3t-value");
        }
    }
    #[test] fn kat_nist_aes256_gcm(){
        // NIST GCM test vector: zero key/IV, 16 zero plaintext, no AAD via raw crate check
        let cipher=Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&[0u8;32]));
        let ct=cipher.encrypt(Nonce::from_slice(&[0u8;12]),Payload{msg:&[0u8;16],aad:&[]}).unwrap();
        let hex:Vec<String>=ct.iter().map(|b|format!("{b:02x}")).collect();
        assert_eq!(hex.concat(),"cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919");
    }
    #[test] fn tamper_and_aad_fail(){
        let e=bx().encrypt("figma",Field::AccessToken,"tok").unwrap();
        assert!(bx().decrypt("other",Field::AccessToken,&e).is_err());
        assert!(bx().decrypt("figma",Field::RefreshToken,&e).is_err());
        assert!(SecretBox::from_key_bytes([8u8;32]).decrypt("figma",Field::AccessToken,&e).is_err());
        let mut bad=e.clone(); bad.pop(); bad.push(if e.ends_with('A'){'B'}else{'A'});
        assert!(bx().decrypt("figma",Field::AccessToken,&bad).is_err());
        assert!(bx().decrypt("figma",Field::AccessToken,&e.replacen("v1.","v2.",1)).is_err());
    }
    #[test] fn nonce_unique_1000(){
        let s:HashSet<String>=(0..1000).map(|_|bx().encrypt("figma",Field::AccessToken,"same").unwrap()).collect();
        assert_eq!(s.len(),1000);
    }
    #[test] fn key_loading(){
        assert!(SecretBox::from_b64("AA").is_err());
        assert!(SecretBox::from_b64("!!!").is_err());
        let dir=std::env::temp_dir().join(format!("og-key-test-{}",std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(SecretBox::load_inner(&dir,false).unwrap().is_none());
        let key=base64url_encode(&[9u8;32]);
        std::fs::write(dir.join("upstream-oauth.key"),&key).unwrap();
        #[cfg(unix)]{
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("upstream-oauth.key"),std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(SecretBox::load_inner(&dir,false).is_err());
            std::fs::set_permissions(dir.join("upstream-oauth.key"),std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(SecretBox::load_inner(&dir,false).unwrap().is_some());
        assert!(!format!("{:?}",bx()).contains("070707"));
        std::fs::remove_dir_all(&dir).ok();
    }
    #[test] fn verifier_and_state(){
        assert_eq!(crate::oauth::pkce_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
                   "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let s:HashSet<String>=(0..1000).map(|_|generate_code_verifier().unwrap()).collect();
        assert_eq!(s.len(),1000);
        assert!(s.iter().all(|v|v.len()==43&&v.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_')));
        assert_eq!(state_hash("abc"),sha256_hex(b"abc"));
    }
}
