use anyhow::Result;
use async_trait::async_trait;
use serde_json::{json, Value as JsonValue};
use std::sync::Arc;
use tianshu::{
    context::WorkflowContext,
    llm::{LlmProvider, LlmRequest, LlmMessage},
    stage::{StageBase, StageOutcome},
    tool::ToolRegistry,
    tool_loop::ToolLoopConfig,
};
use crate::stages::{CodingStage, prompts::implement_system_prompt};

pub struct ImplementStage {
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
}

impl ImplementStage {
    pub fn new(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self { llm, tools }
    }
}

#[async_trait]
impl StageBase<CodingStage> for ImplementStage {
    fn stage_key(&self) -> CodingStage { CodingStage::Implement }
    fn step_keys(&self) -> &[&str] { &["implement_code"] }

    async fn execute(&self, ctx: &mut WorkflowContext) -> Result<StageOutcome<CodingStage>> {
        let architecture: JsonValue = ctx.get_state("architecture", json!({})).await?;
        let output_dir = ctx.case.resource_data
            .as_ref()
            .and_then(|d| d["output_dir"].as_str())
            .unwrap_or("./generated_workflow")
            .to_string();

        let arch_str = serde_json::to_string_pretty(&architecture)?;

        let result = ctx.tool_step(
            "implement_code",
            &*self.llm,
            &self.tools,
            LlmRequest {
                model: String::new(),
                system_prompt: Some(implement_system_prompt()),
                messages: vec![LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Architecture spec:\n{arch_str}\n\nOutput directory: {output_dir}\n\nImplement the complete Rust project. Use write_file to create each file. Start with Cargo.toml, then src/main.rs, then all module files. When done with ALL files, output exactly: IMPLEMENTATION_COMPLETE"
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                }],
                temperature: Some(0.2),
                max_tokens: None,
                tools: Some(self.tools.to_llm_tools()),
            },
            &ToolLoopConfig { max_rounds: 30, max_concurrency: 1 },
        ).await?;

        tracing::info!(
            rounds = result.rounds,
            tool_calls = result.total_tool_calls,
            "Implementation complete"
        );

        Ok(StageOutcome::next(CodingStage::Validate))
    }
}
