use super::*;
use axum::{
    http::{header, HeaderMap},
    Form,
};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;

const TEXT: &[u8] = b"budget\r\nconfirmed\n";
pub(super) const REV: &str = "0123456789abcdef0123456789abcdef";

async fn dsm(headers: HeaderMap, Form(f): Form<HashMap<String, String>>) -> Response {
    let api = f.get("api").unwrap().as_str();
    let method = f.get("method").unwrap().as_str();
    if method == "login" {
        assert_eq!(api, "SYNO.API.Auth");
        assert_eq!(f["account"], "alice-nas");
        assert_eq!(f["passwd"], "fixture-password");
        assert!(headers.get(header::COOKIE).is_none());
        let mut res =
            Json(json!({"success":true,"data":{"sid":"fixture-session"}})).into_response();
        res.headers_mut().insert(
            header::SET_COOKIE,
            "id=fixture-session; Path=/webapi; HttpOnly"
                .parse()
                .unwrap(),
        );
        return res;
    }
    assert_eq!(headers.get(header::COOKIE).unwrap(), "id=fixture-session");
    assert!(!f.contains_key("_sid") && !f.contains_key("passwd"));
    let directory = json!({"path":"/home","name":"home","isdir":true,"additional":{"real_path":"/volume1/home"}});
    let file = json!({"path":"/home/Budget.txt","name":"Budget.txt","isdir":false,"additional":{"real_path":"/volume1/home/Budget.txt","size":TEXT.len(),"time":{"mtime":42,"ctime":40}}});
    let outside = json!({"path":"/home/Outside.txt","name":"Outside.txt","isdir":false,"additional":{"real_path":"/volume1/other/Outside.txt","size":200}});
    let value = match (api, method) {
        ("SYNO.FileStation.Info", "get") | ("SYNO.API.Auth", "logout") => json!({}),
        ("SYNO.FileStation.List", "list_share") => json!({"shares":[directory],"total":1}),
        ("SYNO.FileStation.List", "list") => {
            assert_eq!(f["folder_path"], r#""/home""#);
            json!({"files":[file,outside],"total":2})
        }
        ("SYNO.FileStation.List", "getinfo") => {
            let paths: Vec<String> = serde_json::from_str(&f["path"]).unwrap();
            let row = match paths[0].as_str() {
                "/home" => directory,
                "/home/Budget.txt" => file,
                "/home/Outside.txt" => outside,
                other => panic!("invalid path forwarded: {other}"),
            };
            json!({"files":[row]})
        }
        ("SYNO.FileStation.Download", "download") => {
            assert_eq!(f["path"], r#"["/home/Budget.txt"]"#);
            return TEXT.to_vec().into_response();
        }
        _ => panic!("unexpected Synology method"),
    };
    Json(json!({"success":true,"data":value})).into_response()
}

pub(super) async fn fixture(db: &PgPool) -> (tempfile::NamedTempFile, nas::Settings) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("http://{}", listener.local_addr().unwrap());
    let api = Router::new().route("/webapi/entry.cgi", post(dsm));
    tokio::spawn(async move { axum::serve(listener, api).await.unwrap() });
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let key = [17u8; 32];
    file.write_all(&key).unwrap();
    file.flush().unwrap();
    let mut cipher=json!({"url":"https://nas.example","account":"alice-nas","password":"fixture-password","label":"本人 NAS"}).to_string().into_bytes();
    let crypt = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).unwrap());
    let nonce = [9u8; 12];
    crypt
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(format!("alice:{REV}").as_bytes()),
            &mut cipher,
        )
        .unwrap();
    let mut bytes = nonce.to_vec();
    bytes.extend(cipher);
    let digest = format!("{:x}", Sha256::digest(b"https://nas.example\0alice-nas"));
    sqlx::query("INSERT INTO nas_bindings(owner,account_hash,ciphertext,revision,updated,usable,binding_id) VALUES('alice',$1,$2,$3,1,true,'aabbccddeeff01234567890123456789')").bind(digest).bind(bytes).bind(REV).execute(db).await.unwrap();
    let config = nas::Settings {
        key: Some(file.path().into()),
        endpoint: Some("https://nas.example".parse().unwrap()),
        connect: Some(remote.parse().unwrap()),
    };
    (file, config)
}

pub(super) async fn check(s: &Authority, token: &str, workspace: &Value) {
    fn call(name: &str, args: Value) -> Command {
        Command {
            protocol: 1,
            action: Action::Execute,
            tool: Some(name.into()),
            arguments: args.as_object().unwrap().clone(),
            output: None,
        }
    }
    let info = s
        .dispatch(call("connections_list", json!({})), token)
        .await
        .unwrap();
    assert_eq!(info["nas"][0]["label"], "本人 NAS");
    assert!(!info.to_string().contains("fixture-password"));
    let roots = s
        .dispatch(call("nas_roots", json!({"workspace":workspace})), token)
        .await
        .unwrap();
    assert_eq!(roots["complete"], true);
    let root = &roots["roots"][0]["name"];
    assert!(root.as_str().unwrap().starts_with("nas_01234567_"));
    // The Agent uses the same containment checks with content search and verified byte reads.
    let session =
        company_agent::synology::Session::loopback_fixture(s.nas.connect.as_ref().unwrap())
            .unwrap();
    let credentials = company_agent::synology::binding::Credentials {
        url: "https://nas.example".into(),
        account: "alice-nas".into(),
        password: "fixture-password".into(),
        label: None,
    };
    session
        .login(&credentials.account, &credentials.password)
        .await
        .unwrap();
    let content = company_agent::bound_reads::nas::perform(
        &session,
        REV,
        &credentials,
        "nas_search",
        &json!({"root":root,"query":"cOnFiRMeD","mode":"content"}),
    )
    .await
    .unwrap();
    assert_eq!(content["matches"][0]["path"], "Budget.txt");
    assert_eq!(content["matches"][0]["location"], "line:2");
    assert_eq!(content["incomplete"], true);
    let bytes = company_agent::bound_reads::nas::read_bytes(
        &session,
        REV,
        root.as_str().unwrap(),
        "Budget.txt",
    )
    .await
    .unwrap();
    assert_eq!(bytes, TEXT);
    assert!(company_agent::bound_reads::nas::read_bytes(
        &session,
        REV,
        root.as_str().unwrap(),
        "Outside.txt"
    )
    .await
    .is_err());
    session.logout().await.unwrap();
    let entries = s
        .dispatch(
            call("nas_list", json!({"workspace":workspace,"root":root})),
            token,
        )
        .await
        .unwrap();
    assert_eq!(entries["filtered"], true);
    assert_eq!(entries["entries"].as_array().unwrap().len(), 1);
    let found = s
        .dispatch(
            call(
                "nas_search",
                json!({"workspace":workspace,"root":root,"query":"budget"}),
            ),
            token,
        )
        .await
        .unwrap();
    assert_eq!(found["matches"][0]["path"], "Budget.txt");
    assert_eq!(found["incomplete"], true);
    let read = |path: &str| {
        call(
            "nas_read",
            json!({"workspace":workspace,"root":root,"path":path,"start":1,"limit":1}),
        )
    };
    let view = s.dispatch(read("Budget.txt"), token).await.unwrap();
    assert_eq!(
        view["blocks"],
        json!([{"location":"line:2","text":"confirmed"}])
    );
    assert_eq!(view["sha256"], format!("{:x}", Sha256::digest(TEXT)));
    assert!(s.dispatch(read("Outside.txt"), token).await.is_err());
    assert!(s.dispatch(read("../Budget.txt"), token).await.is_err());
    sqlx::query("UPDATE nas_bindings SET usable=false WHERE owner='alice' AND revision=$1")
        .bind(REV)
        .execute(&s.db)
        .await
        .unwrap();
    assert!(s.dispatch(read("Budget.txt"), token).await.is_err());
}
