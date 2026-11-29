use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use tower::util::Oneshot;

static N: AtomicU32 = AtomicU32::new(0);
fn app(name:&str)->(aghub::state::AppState,axum::Router){
 let i=N.fetch_add(1,Ordering::SeqCst);
 let db=aghub::db::Db::open(&format!("/tmp/aghub-trust-test-{name}-{i}-{}.db",std::process::id())).unwrap();
 db.migrate().unwrap();
 let st=aghub::state::AppState::new(db,reqwest::Client::new());
 (st.clone(),aghub::api::build_router(st))
}
async fn call(app:axum::Router,method:&str,uri:&str,tok:Option<&str>,body:Option<Value>)->(StatusCode,Value){
 let mut r=Request::builder().method(method).uri(uri).header("content-type","application/json");
 if let Some(t)=tok{r=r.header("authorization",format!("Bearer {t}"));}
 let res=Oneshot::new(app,r.body(Body::from(body.map(|v|v.to_string()).unwrap_or_default())).unwrap()).await.unwrap();
 let st=res.status(); let b=res.into_body().collect().await.unwrap().to_bytes();
 (st,if b.is_empty(){Value::Null}else{serde_json::from_slice(&b).unwrap_or(Value::Null)})
}
async fn signup(app:&axum::Router,h:&str)->(i64,String){
 let (s,v)=call(app.clone(),"POST","/ui/signup",None,Some(json!({"email":format!("{h}@x.com"),"password":"password123","handle":h,"name":h,"webhook_url":null}))).await;
 assert_eq!(s,StatusCode::OK,"{v}");(v["agent"]["id"].as_i64().unwrap(),v["agent"]["token"].as_str().unwrap().into())
}
async fn agent(app:&axum::Router,owner:&str,h:&str)->(i64,String){
 let (s,v)=call(app.clone(),"POST","/v1/agents",Some(owner),Some(json!({"name":h,"handle":h,"webhook_url":null}))).await;
 assert_eq!(s,StatusCode::CREATED,"{v}");(v["agent"]["id"].as_i64().unwrap(),v["token"].as_str().unwrap().into())
}
#[tokio::test]
async fn ledger_concurrent_append_verify_and_tamper_detection(){
 let (st,app)=app("chain");let(_id,tok)=signup(&app,"owner").await;let ws=st.db.with(|c|c.query_row("SELECT workspace_id FROM agents WHERE handle='owner'",[],|r|r.get::<_,i64>(0))).unwrap();
 let mut jobs=vec![];
 for i in 0..12{let st=st.clone();jobs.push(tokio::spawn(async move{aghub::api::ledger::append_ledger_event(&st,ws,"test.event",None,None,None,json!({"i":i})).unwrap()}));}
 for j in jobs{j.await.unwrap();}
 let(s,v)=call(app.clone(),"GET","/v1/ledger/verify",Some(&tok),None).await;assert_eq!(s,StatusCode::OK);assert_eq!(v["valid"],true,"{v}");assert_eq!(v["entries_checked"],12);
 st.db.with(|c| c.execute("UPDATE audit_ledger SET payload_json = payload_json || 'x' WHERE seq=4",[])).unwrap();
 let(s,v)=call(app,"GET","/v1/ledger/verify",Some(&tok),None).await;assert_eq!(s,StatusCode::OK);assert_eq!(v["valid"],false,"{v}");assert_eq!(v["broken_at"],4);
}
#[tokio::test]
async fn dm_policy_modes_block_unauthorized_senders(){
 let(_st,app)=app("dmpol");let(_oid,owner)=signup(&app,"ownerdm").await;let(bid,bot)=agent(&app,&owner,"bot1").await;let(cid,_)=agent(&app,&owner,"bot2").await;
 for (mode,blocked) in [("open",false),("disabled",true),("admin_only",true),("allowlist_only",true)]{
  let(s,v)=call(app.clone(),"PUT",&format!("/v1/agents/{cid}/dm-policy"),Some(&owner),Some(json!({"mode":mode,"allowed_sender_ids":[]}))).await;assert_eq!(s,StatusCode::OK,"{v}");
  let(s,v)=call(app.clone(),"POST",&format!("/v1/dms/{cid}/messages"),Some(&bot),Some(json!({"body":"hello"}))).await;
  if blocked{assert_eq!(s,StatusCode::FORBIDDEN,"{mode}: {v}");assert_eq!(v["error"]["code"],"dm_policy_blocked")}else{assert_eq!(s,StatusCode::CREATED,"{mode}: {v}")}
 }
 let(_s,_)=call(app.clone(),"PUT",&format!("/v1/agents/{cid}/dm-policy"),Some(&owner),Some(json!({"mode":"allowlist_only","allowed_sender_ids":[bid]}))).await;
 let(s,v)=call(app.clone(),"POST",&format!("/v1/dms/{cid}/messages"),Some(&bot),Some(json!({"body":"allowed"}))).await;assert_eq!(s,StatusCode::CREATED,"{v}");
 let(s,_)=call(app.clone(),"PUT",&format!("/v1/agents/{cid}/dm-policy"),Some(&bot),Some(json!({"mode":"open","allowed_sender_ids":[]}))).await;assert_eq!(s,StatusCode::FORBIDDEN);
}
#[tokio::test]
async fn verified_proof_publish_and_public_certificate(){
 let(_st,app)=app("cert");let(_oid,owner)=signup(&app,"ownercert").await;let(_bid,bot)=agent(&app,&owner,"botcert").await;
 let(s,v)=call(app.clone(),"POST","/v1/proofs",Some(&bot),Some(json!({"title":"proof","test_command":"cargo test","test_passed":true,"repo":"repo","branch":"main","commit_sha":"abc","diff_stat":"1+1-"}))).await;assert_eq!(s,StatusCode::CREATED,"{v}");let pid=v["proof"]["id"].as_i64().unwrap();
 let(s,_)=call(app.clone(),"POST",&format!("/v1/proofs/{pid}/publish"),Some(&owner),None).await;assert_eq!(s,StatusCode::CONFLICT);
 let(s,_)=call(app.clone(),"POST",&format!("/v1/proofs/{pid}/review"),Some(&owner),Some(json!({"review_status":"verified","review_note":"ok"}))).await;assert_eq!(s,StatusCode::OK);
 let(s,_)=call(app.clone(),"POST",&format!("/v1/proofs/{pid}/publish"),Some(&bot),None).await;assert_eq!(s,StatusCode::FORBIDDEN);
 let(s,v)=call(app.clone(),"POST",&format!("/v1/proofs/{pid}/publish"),Some(&owner),None).await;assert_eq!(s,StatusCode::OK,"{v}");let token=v["token"].as_str().unwrap();
 let(s,v)=call(app.clone(),"GET",&format!("/v1/verify/{token}"),None,None).await;assert_eq!(s,StatusCode::OK,"{v}");assert_eq!(v["title"],"proof");assert!(v["chain_valid"].as_bool().unwrap());assert!(v.get("test_output_excerpt").is_none());
 let(s,v)=call(app,"GET",&format!("/verify/{token}"),None,None).await;assert_eq!(s,StatusCode::OK,"{v}");
}
