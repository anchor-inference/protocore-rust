// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the policy tests share: a drive's witness over in-memory ports,
//! and stand-ins for the ports compaction never calls.

#![allow(dead_code)]

use std::sync::Arc;

use arc_swap::ArcSwap;
use protocore::ports::drive::EventStream;
use protocore::ports::hooks::HookManager;
use protocore::ports::llm::LlmProvider;
use protocore::ports::stores::{BlobStore, SkillStore};
use protocore::ports::{CallCx, DriveId, NativeDrive, Ports};
use protocore::tests_support::adapters::{
    InMemoryBlobStore, InMemoryEventStream, InMemoryHookManager,
};

/// A drive's witness over `llm` and `blobs`; the drive stays open while the
/// returned guard lives.
pub fn cx_with(
    llm: Arc<dyn LlmProvider>,
    blobs: Arc<dyn BlobStore>,
) -> (CallCx, Box<dyn std::any::Any>) {
    let ports = Ports::new(
        llm,
        Arc::new(stubs::Registry),
        Arc::new(InMemoryEventStream::new()) as Arc<dyn EventStream>,
        Arc::new(InMemoryHookManager::new()) as Arc<dyn HookManager>,
        Arc::new(stubs::Skills) as Arc<dyn SkillStore>,
        blobs,
    );
    let cell = Arc::new(ArcSwap::from_pointee(ports));
    let (drive, pull) = NativeDrive::open();
    (
        CallCx::new(drive, cell, DriveId::next(), "run-1", "tenant-1"),
        Box::new(pull),
    )
}

/// An in-memory blob store, as a port.
pub fn memory_blobs() -> Arc<InMemoryBlobStore> {
    Arc::new(InMemoryBlobStore::new())
}

mod stubs {
    //! Ports the tests above never call.

    use std::sync::Arc;

    use protocore::ports::contract::*;
    use protocore::ports::stores::SkillStore;
    use protocore::ports::tools::{GroupDeclaration, SurfaceArgs, ToolSearchArgs};
    use protocore::ports::tools::{Tool, ToolRegistry};
    use protocore::ports::{CallCx, PortError, PortFuture, ready};

    fn unused<T>() -> Result<T, PortError> {
        Err(PortError::exception(
            ["builtins.NotImplementedError"],
            "not used by this test",
        ))
    }

    pub struct Registry;
    impl ToolRegistry for Registry {
        fn register(&self, _: &CallCx, _: Arc<dyn Tool>) -> Result<(), PortError> {
            unused()
        }
        fn unregister(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
            unused()
        }
        fn get(&self, _: &CallCx, _: &str) -> Result<Option<Arc<dyn Tool>>, PortError> {
            Ok(None)
        }
        fn list_all(&self, _: &CallCx) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            Ok(Vec::new())
        }
        fn list_for_tenant(
            &self,
            _: &CallCx,
            _: &str,
            _: &ToolVisibilityPolicy,
        ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            unused()
        }
        fn filter_by_whitelist(
            &self,
            _: &CallCx,
            _: &[String],
        ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            unused()
        }
        fn search(
            &self,
            _: &CallCx,
            _: &str,
            _: ToolSearchArgs<'_>,
        ) -> Result<Vec<Arc<dyn Tool>>, PortError> {
            unused()
        }
        fn compute_effective_surface(
            &self,
            _: &CallCx,
            _: &str,
            _: &ToolVisibilityPolicy,
            _: SurfaceArgs<'_>,
        ) -> Result<Vec<ToolDefinition>, PortError> {
            unused()
        }
        fn declare_group(&self, _: &CallCx, _: GroupDeclaration) -> Result<(), PortError> {
            unused()
        }
        fn undeclare_group(&self, _: &CallCx, _: &str) -> Result<(), PortError> {
            unused()
        }
        fn tool_groups(&self, _: &CallCx) -> Result<Vec<ToolGroup>, PortError> {
            unused()
        }
    }

    pub struct Skills;
    impl SkillStore for Skills {
        fn list<'a>(&'a self, _: &CallCx, _: &str) -> PortFuture<'a, Vec<SkillIndexEntry>> {
            ready(Ok(Vec::new()))
        }
        fn load<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, SkillBundle> {
            ready(unused())
        }
        fn upsert<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: SkillManifest,
            _: String,
        ) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn create<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: SkillUpsertInput,
        ) -> PortFuture<'a, SkillIndexEntry> {
            ready(unused())
        }
        fn update<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: SkillUpsertInput,
        ) -> PortFuture<'a, SkillIndexEntry> {
            ready(unused())
        }
        fn delete<'a>(&'a self, _: &CallCx, _: &str, _: &str) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn set_enabled<'a>(&'a self, _: &CallCx, _: &str, _: &str, _: bool) -> PortFuture<'a, ()> {
            ready(unused())
        }
        fn list_subset<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: Vec<String>,
        ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
            ready(unused())
        }
        fn list_enabled_subset<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: Vec<String>,
        ) -> PortFuture<'a, Vec<SkillIndexEntry>> {
            ready(unused())
        }
        fn list_files<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
        ) -> PortFuture<'a, Vec<SkillFileRef>> {
            ready(unused())
        }
        fn load_file<'a>(
            &'a self,
            _: &CallCx,
            _: &str,
            _: &str,
            _: &str,
        ) -> PortFuture<'a, Option<Vec<u8>>> {
            ready(unused())
        }
    }
}

/// A value several parties of a test share; reached in a closure, as every
/// native lock is.
pub struct Shared<T>(protocore::exec::lock::LevelLock<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Arc<Self> {
        Arc::new(Self(protocore::exec::lock::LevelLock::new(
            protocore::exec::lock::Level::Cell,
            value,
        )))
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        self.0.with(f)
    }
}

impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self(protocore::exec::lock::LevelLock::new(
            protocore::exec::lock::Level::Cell,
            T::default(),
        ))
    }
}
