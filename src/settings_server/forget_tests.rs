//! **Forget** on the settings page (`link_routes::post_forget`, agent-settings.md section 4.6): it forgets one cloud's link through
//! that cloud's own connection, only from this computer and behind the session and CSRF token, and not the shared backlog's.
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use serde_json::Value;
use tower::ServiceExt;

use super::test_support::*;
use super::*;
use crate::connector::CloudLink;
use crate::link::fake_cloud::{self};
use crate::tray::agent::CloudConn;

#[derive(Default)]
struct Conn(AtomicUsize);
impl CloudConn for Conn {
    fn connected(&self) -> CloudLink {
        CloudLink::Connected
    }
    fn forget(&self) -> anyhow::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    app: Router,
    cookie: String,
    csrf: String,
    conn: Arc<Conn>,
}

impl Rig {
    async fn new(with_clouds: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cloud = fake_cloud::spawn().await;
        let env = Env::from_pairs([("RETASKABLE_CLOUD_URL", cloud.base())]);
        let settings = Arc::new(SettingsServer::new(
            dir.path().to_path_buf(),
            4700,
            4700,
            false,
            env,
            || 1_700_000_000,
            |_: i32| {},
            test_keychain(dir.path()),
        ));
        let conn = Arc::new(Conn::default());
        if with_clouds {
            settings.set_clouds(vec![(cloud.base().to_string(), conn.clone() as Arc<dyn CloudConn>)]);
        }
        let app = app(settings.clone());
        let (cookie, csrf) = sign_in(&app, &settings).await;
        Self {
            _dir: dir,
            app,
            cookie,
            csrf,
            conn,
        }
    }

    async fn forget(&self, target: &str, csrf: Option<&str>) -> (StatusCode, Value) {
        let mut req = request("POST", &format!("/api/link/{target}/forget"))
            .header("Origin", format!("http://{HOST}"))
            .header("Cookie", self.cookie.clone());
        if let Some(c) = csrf {
            req = req.header("X-CSRF-Token", c);
        }
        let res = self
            .app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        (status, json_body(res).await)
    }
}

#[tokio::test]
async fn forget_forgets_that_clouds_link_through_its_own_connection() {
    let rig = Rig::new(true).await;
    let (status, body) = rig.forget("custom", Some(&rig.csrf)).await;
    assert_eq!((status, body["forgotten"].as_bool()), (StatusCode::OK, Some(true)));
    assert_eq!(rig.conn.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn forget_needs_the_csrf_token_and_names_a_cloud_this_computer_has() {
    let rig = Rig::new(true).await;
    assert_eq!(rig.forget("custom", None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(rig.forget("custom", Some("wrong")).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(rig.forget("nonsense", Some(&rig.csrf)).await.0, StatusCode::NOT_FOUND);
    // The shared backlog's store is not a cloud: it is not forgotten from here.
    assert_eq!(rig.forget("backlog", Some(&rig.csrf)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(rig.conn.0.load(Ordering::SeqCst), 0, "nothing was forgotten");
}

#[tokio::test]
async fn an_agent_with_no_tray_says_it_cannot_forget() {
    let rig = Rig::new(false).await;
    assert_eq!(
        rig.forget("custom", Some(&rig.csrf)).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}
