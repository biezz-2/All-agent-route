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

#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub issuer: String, pub client_id: String, pub client_secret_enc: Option<String>,
    pub token_endpoint_auth_method: String, pub authorization_endpoint: String,
    pub token_endpoint: String, pub registration_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>, pub scope: Option<String>,
    pub resource: Option<String>, pub redirect_uri: String,
}
pub fn save_client(conn:&Connection,server_id:&str,c:&Client,now_ms:i64)->Result<(),String>{
    conn.execute("INSERT INTO upstream_oauth_clients(server_id,issuer,client_id,client_secret_enc,token_endpoint_auth_method,authorization_endpoint,token_endpoint,registration_endpoint,revocation_endpoint,scope,resource,redirect_uri,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13)
        ON CONFLICT(server_id) DO UPDATE SET issuer=excluded.issuer,client_id=excluded.client_id,client_secret_enc=excluded.client_secret_enc,token_endpoint_auth_method=excluded.token_endpoint_auth_method,authorization_endpoint=excluded.authorization_endpoint,token_endpoint=excluded.token_endpoint,registration_endpoint=excluded.registration_endpoint,revocation_endpoint=excluded.revocation_endpoint,scope=excluded.scope,resource=excluded.resource,redirect_uri=excluded.redirect_uri,updated_at=excluded.updated_at",
        params![server_id,c.issuer,c.client_id,c.client_secret_enc,c.token_endpoint_auth_method,c.authorization_endpoint,c.token_endpoint,c.registration_endpoint,c.revocation_endpoint,c.scope,c.resource,c.redirect_uri,now_ms])
        .map_err(err)?; Ok(())
}
pub fn load_client(conn:&Connection,server_id:&str)->Result<Option<Client>,String>{
    conn.query_row("SELECT issuer,client_id,client_secret_enc,token_endpoint_auth_method,authorization_endpoint,token_endpoint,registration_endpoint,revocation_endpoint,scope,resource,redirect_uri FROM upstream_oauth_clients WHERE server_id=?1",
        params![server_id],|r|Ok(Client{issuer:r.get(0)?,client_id:r.get(1)?,client_secret_enc:r.get(2)?,
            token_endpoint_auth_method:r.get(3)?,authorization_endpoint:r.get(4)?,token_endpoint:r.get(5)?,
            registration_endpoint:r.get(6)?,revocation_endpoint:r.get(7)?,scope:r.get(8)?,resource:r.get(9)?,redirect_uri:r.get(10)?}))
        .optional().map_err(err)
}
pub fn delete_client(conn:&Connection,server_id:&str)->Result<(),String>{
    conn.execute("DELETE FROM upstream_oauth_clients WHERE server_id=?1",params![server_id]).map_err(err)?; Ok(())
}
/// Any encrypted material present? Used to fail closed when the key is missing.
pub fn has_encrypted_rows(conn:&Connection)->Result<bool,String>{
    let n:i64=conn.query_row("SELECT (SELECT COUNT(*) FROM upstream_oauth_tokens)+(SELECT COUNT(*) FROM upstream_oauth_clients WHERE client_secret_enc IS NOT NULL)+(SELECT COUNT(*) FROM upstream_oauth_pending)",[],|r|r.get(0)).map_err(err)?;
    Ok(n>0)
}
pub fn record_refresh_failure(conn:&Connection,server_id:&str,code:&str,now_ms:i64)->Result<(),String>{
    conn.execute("UPDATE upstream_oauth_tokens SET refresh_failures=refresh_failures+1,last_error_code=?2,last_error_at=?3 WHERE server_id=?1",
        params![server_id,code,now_ms]).map_err(err)?; Ok(())
}
#[derive(Debug, Clone, PartialEq)]
pub struct TokenStatus { pub connected: bool, pub expires_at: Option<i64>, pub scope: Option<String>,
    pub refresh_failures: i64, pub last_error_code: Option<String>, pub has_refresh_token: bool }
pub fn token_status(conn:&Connection,server_id:&str)->Result<TokenStatus,String>{
    let row=conn.query_row("SELECT expires_at,scope,refresh_failures,last_error_code,refresh_token_enc IS NOT NULL FROM upstream_oauth_tokens WHERE server_id=?1",
        params![server_id],|r|Ok(TokenStatus{connected:true,expires_at:r.get(0)?,scope:r.get(1)?,
            refresh_failures:r.get(2)?,last_error_code:r.get(3)?,has_refresh_token:r.get(4)?}))
        .optional().map_err(err)?;
    Ok(row.unwrap_or(TokenStatus{connected:false,expires_at:None,scope:None,refresh_failures:0,last_error_code:None,has_refresh_token:false}))
}
