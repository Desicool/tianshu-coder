use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use tianshu::{
    context::WorkflowContext,
    llm::{LlmProvider, LlmRequest, LlmMessage},
    stage::{StageBase, StageOutcome},
    tool::ToolRegistry,
    tool_loop::ToolLoopConfig,
};
use crate::stages::{CodingStage, prompts::review_system_prompt};

pub struct ReviewStage {
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
}

impl ReviewStage {
    pub fn new(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self { llm, tools }
    }
}

#[async_trait]
impl StageBase<CodingStage> for ReviewStage {
    fn stage_key(&self) -> CodingStage { CodingStage::Review }
    fn step_keys(&self) -> &[&str] { &["review_output"] }

    async fn execute(&self, ctx: &mut WorkflowContext) -> Result<StageOutcome<CodingStage>> {
        let output_dir = ctx.case.resource_data
            .as_ref()
            .and_then(|d| d["output_dir"].as_str())
            .unwrap_or("./generated_workflow")
            .to_string();

        let validation_status: String = ctx
            .get_state("validation_errors", String::new())
            .await
            .map(|errors: String| {
                if errors.is_empty() {
                    "Compilation succeeded with no errors.".to_string()
                } else {
                    format!("Compilation completed with known issues:\n{errors}")
                }
            })
            .unwrap_or_else(|_| "Validation status unknown.".to_string());

        let result = ctx.tool_step(
            "review_output",
            &*self.llm,
            &self.tools,
            LlmRequest {
                model: String::new(),
                system_prompt: Some(review_system_prompt()),
                messages: vec![LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Review the generated project at {output_dir}.\n\n\
                        Validation status: {validation_status}\n\n\
                        Read all source files (Cargo.toml and every .rs file under src/). \
                        Produce a structured Markdown quality report following the format \
                        defined in your instructions."
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                }],
                temperature: Some(0.3),
                max_tokens: None,
                tools: Some(self.tools.to_llm_tools()),
            },
            &ToolLoopConfig { max_rounds: 10, max_concurrency: 5 },
        ).await?;

        tracing::info!(
            rounds = result.rounds,
            tool_calls = result.total_tool_calls,
            "Review complete"
        );

        Ok(StageOutcome::finish("success", &result.final_text))
    }
}
