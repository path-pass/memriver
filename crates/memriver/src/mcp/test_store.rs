//! For this module's tests: a store with global, one global memory and the project `demo`.

use std::fs;
use std::path::{Path, PathBuf};

use memriver_core::content_policy::ContentClassifier;
use memriver_core::models::changes::Op;
use memriver_core::models::session::{Harness, SessionKey};
use memriver_core::repository::directories::DATABASE_FILENAME;
use memriver_core::settings::{Env, Settings};
use memriver_core::{Services, build_services};
use memriver_test_support::Sandbox;
use rusqlite::Connection;

use super::tools::ServerState;
use crate::cli::args::AnyHarness;

pub struct Store {
    pub sandbox: Sandbox,
    home: PathBuf,
    root: PathBuf,
    /// Where `demo` is bound.
    pub work: PathBuf,
    pub env: Env,
}

pub fn store() -> Store {
    let sandbox = Sandbox::new();
    let tmp = fs::canonicalize(sandbox.dir.path()).unwrap();
    let store = Store {
        home: tmp.join("home"),
        root: tmp.join("mem"),
        work: tmp.join("work"),
        env: sandbox.env(),
        sandbox,
    };
    fs::create_dir(&store.work).unwrap();
    let services = store.services(None);
    let global = services.project.ensure_global().unwrap();
    let plan = services.project.plan_root(&store.work, None).unwrap();
    services.project.init_project("demo", &plan).unwrap();
    let shared = Op::create(&global, "user", "the user", "a global memory");
    services.memory.apply(&[shared], "seed", None).unwrap();
    store
}

impl Store {
    pub fn services(&self, classifier: Option<Box<dyn ContentClassifier>>) -> Services {
        build_services(
            &Settings::light(self.root.clone()),
            &self.home,
            &self.env,
            classifier,
        )
    }

    /// What a server registered with `harness` and started in `work` answers from.
    pub fn state(&self, harness: Option<AnyHarness>) -> ServerState {
        ServerState::new(self.services(None), harness, &self.work, &self.env)
    }

    pub fn sql(&self) -> Connection {
        Connection::open(self.root.join(DATABASE_FILENAME)).unwrap()
    }

    /// The session `id`, as its start hook records it: "startup" registers it at once,
    /// "resume" proposes the project.
    pub fn session(&self, harness: Harness, id: &str, directory: &Path, source: &str) {
        let key = SessionKey::new(harness, id).unwrap();
        let sessions = self.services(None).session;
        sessions
            .start_session(&key, source, directory, None, None)
            .unwrap();
    }
}
