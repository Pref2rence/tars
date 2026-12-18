use super::{
    ClientStdio, ClosePolicy, ManagedSession, Result, Server, Session, Settings, failed, invalid, s,
};
use std::sync::Arc;
use tars_app::application::ApplicationError;
use tars_kernel::ids::is_canonical_uuid;

impl Session {
    pub(super) fn new(
        managed: ManagedSession,
        settings: Settings,
        clients: Vec<ClientStdio>,
    ) -> Self {
        Self {
            managed,
            settings,
            clients,
            active: Default::default(),
            closing: Default::default(),
            idle: Default::default(),
            close_gate: Default::default(),
            last_work: Default::default(),
        }
    }

    pub(super) fn begin_close(&self) {
        let active = self.active.lock().unwrap();
        self.closing.cancel();
        if let Some(token) = active.as_ref() {
            token.cancel();
        }
    }

    // Queue the reply before allowing close to release the writer lock.
    pub(super) fn release(&self, reply: impl FnOnce() -> Result<()>) {
        let mut active = self.active.lock().unwrap();
        *active = None;
        let _ = reply();
        self.idle.notify_one();
    }
}

impl Server {
    pub(super) async fn close_session(
        &self,
        id: s::SessionId,
        session: Arc<Session>,
    ) -> Result<s::CloseSessionResponse> {
        let _gate = session.close_gate.lock().await;
        // Concurrent duplicate closes must never close a reopened instance.
        if !self
            .session(&id)
            .is_ok_and(|current| Arc::ptr_eq(&session, &current))
        {
            return Ok(s::CloseSessionResponse::new());
        }
        while session.active.lock().unwrap().is_some() {
            session.idle.notified().await;
        }
        if session.managed.wait_saved().await.is_err() {
            session
                .managed
                .retry_save()
                .await
                .map_err(|_| failed("session save blocked"))?;
        }
        self.host()?
            .close(&session.managed.target(), ClosePolicy::Save)
            .await
            .map_err(|_| failed("session close failed"))?;
        self.sessions.lock().unwrap().remove(&id);
        Ok(s::CloseSessionResponse::new())
    }

    pub(super) async fn delete_session(
        &self,
        id: s::SessionId,
    ) -> Result<s::DeleteSessionResponse> {
        if !is_canonical_uuid(&id.0) {
            return Ok(s::DeleteSessionResponse::new());
        }
        if self.session(&id).is_ok() {
            return Err(invalid("close the session before deleting it"));
        }
        let host = self.host()?;
        let key = id.0.as_ref().into();
        match host.inspect(&key).await {
            Ok(record) if record.definition.workspace_root.is_some() => {}
            Ok(_) | Err(ApplicationError::NotFound) => return Ok(s::DeleteSessionResponse::new()),
            Err(_) => return Err(failed("cannot inspect saved session")),
        }
        match host.delete(key).await {
            Ok(()) | Err(ApplicationError::NotFound) => Ok(s::DeleteSessionResponse::new()),
            Err(ApplicationError::SessionLocked(_) | ApplicationError::SessionActive(_)) => {
                Err(invalid("session is in use"))
            }
            Err(_) => Err(failed("cannot delete saved session")),
        }
    }
}
