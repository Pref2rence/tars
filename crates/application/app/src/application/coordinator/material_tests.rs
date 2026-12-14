use super::{CoordinatorError, SessionCoordinator};
use crate::application::{
    ApplicationError, PreparedCreate, RepairMode, SessionHost,
    agent::{AgentMaterialVersion, AgentUnit},
    tests::support::{definition, normal_fixture},
};
use causa::kernel::{
    BlockContent, BlockMeta, ContentPart, Context, ContextBlock, MediaRef, Role, ToolCallPayload,
};
use causa::runtime::new_block_id;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};
use tars_context::ports::{ContextStoreError, MediaBlobRepository};

struct RacingRead {
    fail_once: AtomicBool,
    coordinator: Weak<SessionCoordinator>,
    base: AgentMaterialVersion,
}

impl MediaBlobRepository for RacingRead {
    fn read_managed_blob(&self, _: &str) -> Result<Option<Vec<u8>>, ContextStoreError> {
        let coord = self.coordinator.upgrade().unwrap();
        let entry = coord.entry.upgrade().unwrap();
        if entry.state.try_lock().is_err() || coord.state.try_lock().is_err() {
            return Err(ContextStoreError::Io(
                "session locks held during media read".into(),
            ));
        }
        if self.fail_once.swap(false, Ordering::Relaxed) {
            return Ok(None);
        }
        // A second edit wins while the first candidate is still loading.
        coord
            .edit_agent_materials(self.base.clone(), vec![])
            .unwrap();
        Ok(Some(b"GIF89a".to_vec()))
    }

    fn write_managed_blob(&self, _: &str, _: &[u8]) -> Result<(), ContextStoreError> {
        unreachable!()
    }
}

async fn race_child_media_read(repair: bool) {
    let host = SessionHost::new(None);
    normal_fixture(&host);
    let session = host
        .create(PreparedCreate::transient(definition(), Context::new()))
        .await
        .unwrap();
    let coord = session.coordinator().unwrap();
    let child = uuid::Uuid::now_v7().to_string();
    let mut descriptor = coord
        .with_entry_unit(|unit| unit.descriptor.clone())
        .unwrap();
    descriptor.agent_id.clone_from(&child);
    let key = format!("media:sha256:{}", crate::media::sha256_hex(b"GIF89a"));
    let context = Context::from_blocks(vec![
        ContextBlock::new(
            new_block_id(),
            BlockContent::Message {
                role: Role::User,
                parts: vec![ContentPart::Media(MediaRef::new("image/gif", key.clone()))],
            },
            BlockMeta::default(),
        ),
        ContextBlock::new(
            new_block_id(),
            BlockContent::ToolCall(ToolCallPayload::new(
                "read_file",
                serde_json::json!({"path":"x"}),
            )),
            BlockMeta::default(),
        ),
    ])
    .unwrap();
    let unit = AgentUnit::new(
        &coord.session_id,
        descriptor,
        1,
        0,
        context,
        vec![],
        Default::default(),
        vec![],
        0,
        None,
    );
    let vault = unit.media_vault.clone();
    coord
        .state
        .lock()
        .unwrap()
        .agents
        .insert(child.clone(), unit);
    let snap = session.read_agent_materials(&child).unwrap();
    vault
        .register_archived(
            &key,
            6,
            Arc::new(RacingRead {
                coordinator: Arc::downgrade(coord),
                fail_once: AtomicBool::new(true),
                base: snap.version.clone(),
            }),
        )
        .unwrap();
    if repair {
        // Reject stale evidence without consuming the repository's first read.
        let mut stale = session
            .prepare_agent_repair(&child, RepairMode::RemoveUnpaired)
            .unwrap();
        stale.claims_revision += 1;
        assert!(matches!(
            session.apply_agent_repair(stale),
            Err(CoordinatorError::Application(ApplicationError::Repair(
                crate::application::RepairError::StaleEvidence
            )))
        ));
    }
    let apply = || {
        if repair {
            let plan = session
                .prepare_agent_repair(&child, RepairMode::RemoveUnpaired)
                .unwrap();
            session.apply_agent_repair(plan)
        } else {
            session.edit_agent_materials(snap.version.clone(), snap.context.blocks().to_vec())
        }
    };
    let first = apply();
    assert!(
        matches!(
            first,
            Err(CoordinatorError::Application(ApplicationError::Media(
                crate::media::MediaError::MissingMedia { .. }
            )))
        ),
        "{first:?}"
    );
    let unchanged = session.read_agent_materials(&child).unwrap();
    assert_eq!(unchanged.version, snap.version);
    assert_eq!(unchanged.context.blocks(), snap.context.blocks());
    let result = apply();
    assert!(
        matches!(
            result,
            Err(CoordinatorError::Application(
                ApplicationError::StaleMaterial
            ))
        ),
        "{result:?}"
    );
    let winner = session.read_agent_materials(&child).unwrap();
    assert_eq!(winner.version.generation, snap.version.generation + 1);
    assert!(winner.context.blocks().is_empty());
}

#[tokio::test]
async fn child_edit_rechecks_after_media_read() {
    race_child_media_read(false).await;
}

#[tokio::test]
async fn child_repair_rechecks_after_media_read() {
    race_child_media_read(true).await;
}
