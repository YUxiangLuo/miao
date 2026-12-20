pub mod plugin;
pub mod secret;
pub mod supervisor;
pub mod tools;

use plugin::AiPluginManager;
use supervisor::AiSupervisor;

#[derive(Default)]
pub struct AiRuntime {
    pub plugin: AiPluginManager,
    pub supervisor: AiSupervisor,
}

impl AiRuntime {
    pub async fn shutdown(&self) {
        self.supervisor.shutdown().await;
    }
}
