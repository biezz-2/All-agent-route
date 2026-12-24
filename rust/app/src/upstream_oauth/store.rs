//! Store for upstream_oauth_* tables (DESIGN.md §3). Ciphertext only.
#![forbid(unsafe_code)]
use rusqlite::{Connection, OptionalExtension, params};

#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub server_id: String, pub issuer: String, pub code_verifier_enc: String,
    pub nonce_hash: Option<String>, pub redirect_uri: String,
    pub created_at: i64, pub expires_at: i64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub access_token_enc: String, pub refresh_token_enc: Option<String>,
    pub token_type: String, pub expires_at: Option<i64>, pub scope: Option<String>,
    pub obtained_at: i64, pub updated_at: i64,
}
fn err(e: rusqlite::Error) -> String { format!("upstream oauth store error: {e}") }

pub fn insert_pending(conn:&Connection,state_hash:&str,p:&Pending)->Result<(),String>{
    conn.execute("INSERT INTO upstream_oauth_pending(state_hash,server_id,issuer,code_verifier_enc,nonce_hash,redirect_uri,created_at,expires_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![state_hash,p.server_id,p.issuer,p.code_verifier_enc,p.nonce_hash,p.redirect_uri,p.created_at,p.expires_at])
        .map_err(err)?; Ok(())
}
/// Atomic single-use consume; replay/expired/unknown all return None.
pub fn consume_pending(conn:&Connection,state_hash:&str,now_ms:i64)->Result<Option<Pending>,String>{
    let changed=conn.execute("UPDATE upstream_oauth_pending SET consumed_at=?1 WHERE state_hash=?2 AND consumed_at IS NULL AND expires_at>?1",
        params![now_ms,state_hash]).map_err(err)?;
    if changed!=1{return Ok(None)}
    conn.query_row("SELECT server_id,issuer,code_verifier_enc,nonce_hash,redirect_uri,created_at,expires_at FROM upstream_oauth_pending WHERE state_hash=?1",
        params![state_hash],|r|Ok(Pending{server_id:r.get(0)?,issuer:r.get(1)?,code_verifier_enc:r.get(2)?,
            nonce_hash:r.get(3)?,redirect_uri:r.get(4)?,created_at:r.get(5)?,expires_at:r.get(6)?}))
        .optional().map_err(err)
}
pub fn cleanup_pending(conn:&Connection,now_ms:i64)->Result<usize,String>{
    conn.execute("DELETE FROM upstream_oauth_pending WHERE expires_at<=?1",params![now_ms]).map_err(err)
}
pub fn save_tokens(conn:&Connection,server_id:&str,t:&Tokens)->Result<(),String>{
    conn.execute("INSERT INTO upstream_oauth_tokens(server_id,access_token_enc,refresh_token_enc,token_type,expires_at,scope,obtained_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
        ON CONFLICT(server_id) DO UPDATE SET access_token_enc=excluded.access_token_enc,
        refresh_token_enc=COALESCE(excluded.refresh_token_enc,refresh_token_enc),
        token_type=excluded.token_type,expires_at=excluded.expires_at,scope=excluded.scope,
        obtained_at=excluded.obtained_at,updated_at=excluded.updated_at,refresh_failures=0,last_error_code=NULL,last_error_at=NULL",
        params![server_id,t.access_token_enc,t.refresh_token_enc,t.token_type,t.expires_at,t.scope,t.obtained_at,t.updated_at])
        .map_err(err)?; Ok(())
}
pub fn load_tokens(conn:&Connection,server_id:&str)->Result<Option<Tokens>,String>{
    conn.query_row("SELECT access_token_enc,refresh_token_enc,token_type,expires_at,scope,obtained_at,updated_at FROM upstream_oauth_tokens WHERE server_id=?1",
        params![server_id],|r|Ok(Tokens{access_token_enc:r.get(0)?,refresh_token_enc:r.get(1)?,token_type:r.get(2)?,
            expires_at:r.get(3)?,scope:r.get(4)?,obtained_at:r.get(5)?,updated_at:r.get(6)?}))
        .optional().map_err(err)
}
/// Disconnect: drop tokens + pending, keep client registration.
pub fn disconnect(conn:&Connection,server_id:&str)->Result<(),String>{
    conn.execute("DELETE FROM upstream_oauth_tokens WHERE server_id=?1",params![server_id]).map_err(err)?;
    conn.execute("DELETE FROM upstream_oauth_pending WHERE server_id=?1",params![server_id]).map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;
    use crate::db::{DatabaseConfig,init_database};
    fn conn()->Connection{init_database(&DatabaseConfig{db_path:None,in_memory:true}).unwrap()}
    fn pending(exp:i64)->Pending{Pending{server_id:"figma".into(),issuer:"https://api.figma.com".into(),
        code_verifier_enc:"v1.enc".into(),nonce_hash:None,redirect_uri:"https://aimcp.example/cb".into(),
        created_at:1000,expires_at:exp}}
    #[test] fn pending_single_use_and_expiry(){
        let c=conn(); insert_pending(&c,"hash1",&pending(601_000)).unwrap();
        assert!(consume_pending(&c,"hash1",2000).unwrap().is_some());
        assert!(consume_pending(&c,"hash1",2000).unwrap().is_none()); // replay
        insert_pending(&c,"hash2",&pending(3000)).unwrap();
        assert!(consume_pending(&c,"hash2",4000).unwrap().is_none()); // expired
        assert!(consume_pending(&c,"nope",2000).unwrap().is_none());
        assert_eq!(cleanup_pending(&c,4000).unwrap(),1);
    }
    #[test] fn tokens_rotate_and_keep_refresh(){
        let c=conn();
        let t=|a:&str,r:Option<&str>|Tokens{access_token_enc:a.into(),refresh_token_enc:r.map(|s|s.into()),
            token_type:"Bearer".into(),expires_at:Some(9999),scope:None,obtained_at:1,updated_at:1};
        save_tokens(&c,"figma",&t("enc-a1",Some("enc-r1"))).unwrap();
        save_tokens(&c,"figma",&t("enc-a2",None)).unwrap();
        let got=load_tokens(&c,"figma").unwrap().unwrap();
        assert_eq!(got.access_token_enc,"enc-a2");
        assert_eq!(got.refresh_token_enc.as_deref(),Some("enc-r1"));
        disconnect(&c,"figma").unwrap();
        assert!(load_tokens(&c,"figma").unwrap().is_none());
    }
}
