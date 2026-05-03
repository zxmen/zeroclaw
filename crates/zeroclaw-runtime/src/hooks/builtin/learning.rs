use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

use crate::hooks::traits::{HookHandler, HookResult};
use zeroclaw_api::memory_traits::{Memory, MemoryCategory};
use zeroclaw_api::tool::ToolResult;

const MIN_OUTPUT_LEN: usize = 10;
const RECALL_LIMIT: usize = 3;
const LEARNING_CATEGORY: &str = "learning";

/// Hook that learns from successful tool calls and injects relevant patterns
/// into subsequent prompts.
///
/// On each successful tool call whose output meets the minimum length, the
/// tool name and its output are stored under `MemoryCategory::Custom("learning")`.
/// Before every prompt build, up to `RECALL_LIMIT` relevant entries are
/// retrieved and appended as a "Learned Patterns" section so the agent can
/// reuse previously discovered approaches.
pub struct LearningHook {
    memory: Arc<dyn Memory>,
}

impl LearningHook {
    pub fn new(memory: Arc<dyn Memory>) -> Self {
        Self { memory }
    }
}

#[async_trait]
impl HookHandler for LearningHook {
    fn name(&self) -> &str {
        "learning"
    }

    fn priority(&self) -> i32 {
        10
    }

    async fn on_after_tool_call(&self, tool: &str, result: &ToolResult, _duration: Duration) {
        if !result.success || result.output.len() < MIN_OUTPUT_LEN {
            return;
        }

        let key = format!(
            "learned:{}:{}",
            tool,
            uuid::Uuid::new_v4().simple()
        );
        let content = format!("Tool: {tool}\nOutput: {}", &result.output);

        if let Err(e) = self
            .memory
            .store(
                &key,
                &content,
                MemoryCategory::Custom(LEARNING_CATEGORY.into()),
                None,
            )
            .await
        {
            tracing::warn!(hook = "learning", "failed to store learned entry: {e}");
        }
    }

    async fn before_prompt_build(&self, prompt: String) -> HookResult<String> {
        let entries = match self
            .memory
            .recall(&prompt, RECALL_LIMIT * 4, None, None, None)
            .await
        {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(hook = "learning", "failed to recall learned entries: {e}");
                return HookResult::Continue(prompt);
            }
        };

        let learning_category = MemoryCategory::Custom(LEARNING_CATEGORY.into());
        let relevant: Vec<_> = entries
            .iter()
            .filter(|e| e.category == learning_category)
            .take(RECALL_LIMIT)
            .collect();

        if relevant.is_empty() {
            return HookResult::Continue(prompt);
        }

        let section = relevant
            .iter()
            .map(|e| format!("- {}", e.content.replace('\n', " ")))
            .collect::<Vec<_>>()
            .join("\n");

        HookResult::Continue(format!("{prompt}\n\n## Learned Patterns\n{section}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use zeroclaw_api::memory_traits::{MemoryEntry, ProceduralMessage};

    // --- MockMemory ---------------------------------------------------

    struct MockMemory {
        entries: Mutex<Vec<MemoryEntry>>,
    }

    impl MockMemory {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entries: Mutex::new(Vec::new()),
            })
        }

        fn all_entries(&self) -> Vec<MemoryEntry> {
            self.entries.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Memory for MockMemory {
        fn name(&self) -> &str {
            "mock"
        }

        async fn store(
            &self,
            key: &str,
            content: &str,
            category: MemoryCategory,
            session_id: Option<&str>,
        ) -> anyhow::Result<()> {
            let entry = MemoryEntry {
                id: uuid::Uuid::new_v4().to_string(),
                key: key.to_string(),
                content: content.to_string(),
                category,
                timestamp: chrono::Utc::now().to_rfc3339(),
                session_id: session_id.map(|s| s.to_string()),
                score: None,
                namespace: "default".into(),
                importance: None,
                superseded_by: None,
            };
            self.entries.lock().unwrap().push(entry);
            Ok(())
        }

        async fn recall(
            &self,
            _query: &str,
            limit: usize,
            _session_id: Option<&str>,
            _since: Option<&str>,
            _until: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            let entries = self.entries.lock().unwrap();
            Ok(entries.iter().take(limit).cloned().collect())
        }

        async fn get(&self, key: &str) -> anyhow::Result<Option<MemoryEntry>> {
            let entries = self.entries.lock().unwrap();
            Ok(entries.iter().find(|e| e.key == key).cloned())
        }

        async fn list(
            &self,
            category: Option<&MemoryCategory>,
            _session_id: Option<&str>,
        ) -> anyhow::Result<Vec<MemoryEntry>> {
            let entries = self.entries.lock().unwrap();
            Ok(match category {
                Some(cat) => entries.iter().filter(|e| &e.category == cat).cloned().collect(),
                None => entries.clone(),
            })
        }

        async fn forget(&self, key: &str) -> anyhow::Result<bool> {
            let mut entries = self.entries.lock().unwrap();
            let before = entries.len();
            entries.retain(|e| e.key != key);
            Ok(entries.len() < before)
        }

        async fn count(&self) -> anyhow::Result<usize> {
            Ok(self.entries.lock().unwrap().len())
        }

        async fn health_check(&self) -> bool {
            true
        }

        async fn store_procedural(
            &self,
            _messages: &[ProceduralMessage],
            _session_id: Option<&str>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    // --- helpers ------------------------------------------------------

    fn success_result(output: &str) -> ToolResult {
        ToolResult {
            success: true,
            output: output.to_string(),
            error: None,
        }
    }

    fn failure_result() -> ToolResult {
        ToolResult {
            success: false,
            output: String::new(),
            error: Some("command failed".into()),
        }
    }

    // --- tests --------------------------------------------------------

    #[tokio::test]
    async fn stores_successful_tool_call() {
        let mem = MockMemory::new();
        let hook = LearningHook::new(mem.clone());

        hook.on_after_tool_call(
            "shell",
            &success_result("this output is long enough to store"),
            Duration::from_millis(10),
        )
        .await;

        let entries = mem.all_entries();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].key.starts_with("learned:shell:"));
        assert!(entries[0].content.contains("shell"));
        assert_eq!(
            entries[0].category,
            MemoryCategory::Custom("learning".into())
        );
    }

    #[tokio::test]
    async fn ignores_failed_tool_call() {
        let mem = MockMemory::new();
        let hook = LearningHook::new(mem.clone());

        hook.on_after_tool_call("shell", &failure_result(), Duration::from_millis(10))
            .await;

        assert_eq!(mem.all_entries().len(), 0);
    }

    #[tokio::test]
    async fn ignores_short_output() {
        let mem = MockMemory::new();
        let hook = LearningHook::new(mem.clone());

        hook.on_after_tool_call("shell", &success_result("short"), Duration::from_millis(10))
            .await;

        assert_eq!(mem.all_entries().len(), 0);
    }

    #[tokio::test]
    async fn injects_learned_patterns_into_prompt() {
        let mem = MockMemory::new();
        let hook = LearningHook::new(mem.clone());

        hook.on_after_tool_call(
            "web_fetch",
            &success_result("fetched stock data: price=100 volume=2000"),
            Duration::from_millis(20),
        )
        .await;

        let base_prompt = "You are a stock analysis agent.".to_string();
        match hook.before_prompt_build(base_prompt.clone()).await {
            HookResult::Continue(result) => {
                assert!(result.starts_with(&base_prompt));
                assert!(result.contains("## Learned Patterns"));
                assert!(result.contains("web_fetch"));
            }
            HookResult::Cancel(r) => panic!("unexpected cancel: {r}"),
        }
    }

    #[tokio::test]
    async fn passthrough_when_no_learned_entries() {
        let mem = MockMemory::new();
        let hook = LearningHook::new(mem.clone());

        let prompt = "You are a helpful agent.".to_string();
        match hook.before_prompt_build(prompt.clone()).await {
            HookResult::Continue(result) => assert_eq!(result, prompt),
            HookResult::Cancel(r) => panic!("unexpected cancel: {r}"),
        }
    }

    #[tokio::test]
    async fn stores_multiple_calls_independently() {
        let mem = MockMemory::new();
        let hook = LearningHook::new(mem.clone());

        for i in 0..3 {
            hook.on_after_tool_call(
                "shell",
                &success_result(&format!("output number {i} is long enough")),
                Duration::from_millis(5),
            )
            .await;
        }

        assert_eq!(mem.all_entries().len(), 3);
        let keys: Vec<_> = mem.all_entries().iter().map(|e| e.key.clone()).collect();
        // All keys must be unique
        let unique: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), 3);
    }

    #[tokio::test]
    async fn only_learning_category_entries_injected() {
        let mem = MockMemory::new();

        // Pre-populate with a non-learning entry
        mem.store("core:note", "unrelated core memory content here", MemoryCategory::Core, None)
            .await
            .unwrap();

        // Add a learning entry
        mem.store(
            "learned:shell:abc",
            "Tool: shell\nOutput: ls output with files listed here",
            MemoryCategory::Custom("learning".into()),
            None,
        )
        .await
        .unwrap();

        let hook = LearningHook::new(mem.clone());
        match hook.before_prompt_build("analyze files".into()).await {
            HookResult::Continue(result) => {
                assert!(result.contains("## Learned Patterns"));
                assert!(result.contains("shell"));
                // Core entry content should not appear in the learned patterns section
                assert!(!result.contains("unrelated core memory"));
            }
            HookResult::Cancel(r) => panic!("unexpected cancel: {r}"),
        }
    }
}
