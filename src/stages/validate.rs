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
    workflow::PollPredicate,
};
use crate::stages::{CodingStage, prompts::validate_system_prompt};

pub struct ValidateStage {
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
}

impl ValidateStage {
    pub fn new(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self { llm, tools }
    }
}

#[async_trait]
impl StageBase<CodingStage> for ValidateStage {
    fn stage_key(&self) -> CodingStage { CodingStage::Validate }
    fn step_keys(&self) -> &[&str] { &["validate_compile"] }

    async fn execute(&self, ctx: &mut WorkflowContext) -> Result<StageOutcome<CodingStage>> {
        // Check whether we are resuming after a Waiting state (user responded).
        let user_responses: JsonValue = ctx.case.resource_data
            .as_ref()
            .and_then(|d| d.get("user_responses"))
            .cloned()
            .unwrap_or(json!(null));

        if !user_responses.is_null() {
            // We re-entered after a waiting predicate was satisfied.
            let latest_response = user_responses
                .as_array()
                .and_then(|arr| arr.last())
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();

            if latest_response.contains("continue") || latest_response.contains("review") {
                // User wants to proceed to review despite errors.
                return Ok(StageOutcome::next(CodingStage::Review));
            } else if latest_response.contains("abort") {
                let errors: String = ctx.get_state("validation_errors", String::new()).await?;
                return Ok(StageOutcome::finish("aborted", &errors));
            } else {
                // User provided new instructions — reset attempts and clear checkpoint to retry.
                ctx.set_state("validate_attempts", 0u32).await?;
                ctx.clear_step("validate_compile").await?;
            }
        }

        // Read attempt counter and increment it.
        let attempts: u32 = ctx.get_state("validate_attempts", 0u32).await?;
        let new_attempts = attempts + 1;
        ctx.set_state("validate_attempts", new_attempts).await?;

        // Optionally surface prior errors if this is a retry run.
        let prior_errors: String = ctx.get_state("validation_errors", String::new()).await?;
        let output_dir = ctx.case.resource_data
            .as_ref()
            .and_then(|d| d["output_dir"].as_str())
            .unwrap_or("./generated_workflow")
            .to_string();

        let user_content = if prior_errors.is_empty() {
            format!(
                "Run `cargo check` in the project directory: {output_dir}\n\
                Fix any compilation errors you find. When the project compiles cleanly, \
                output exactly: COMPILATION_SUCCESS\n\
                If you cannot fix all errors after five attempts, output: \
                COMPILATION_FAILED: <summary>"
            )
        } else {
            format!(
                "Previous validation attempt(s) left the following errors:\n\n\
                {prior_errors}\n\n\
                Run `cargo check` again in: {output_dir}\n\
                Fix all remaining compilation errors. When clean, output exactly: \
                COMPILATION_SUCCESS\n\
                If you cannot fix all errors after five attempts, output: \
                COMPILATION_FAILED: <summary>"
            )
        };

        let result = ctx.tool_step(
            "validate_compile",
            &*self.llm,
            &self.tools,
            LlmRequest {
                model: String::new(),
                system_prompt: Some(validate_system_prompt()),
                messages: vec![LlmMessage {
                    role: "user".to_string(),
                    content: user_content,
                    tool_calls: None,
                    tool_call_id: None,
                }],
                temperature: Some(0.1),
                max_tokens: None,
                tools: Some(self.tools.to_llm_tools()),
            },
            &ToolLoopConfig { max_rounds: 20, max_concurrency: 1 },
        ).await?;

        tracing::info!(
            rounds = result.rounds,
            tool_calls = result.total_tool_calls,
            attempts = new_attempts,
            "Validation loop finished"
        );

        if result.final_text.contains("COMPILATION_SUCCESS") {
            // Clear attempt counter on success.
            ctx.set_state("validate_attempts", 0u32).await?;
            ctx.set_state("validation_errors", String::new()).await?;
            return Ok(StageOutcome::next(CodingStage::Review));
        }

        // Extract error summary from sentinel line if present.
        let errors_summary = result.final_text
            .lines()
            .find(|l| l.trim_start().starts_with("COMPILATION_FAILED:"))
            .map(|l| l.trim_start_matches("COMPILATION_FAILED:").trim().to_string())
            .unwrap_or_else(|| result.final_text.clone());

        ctx.set_state("validation_errors", errors_summary.clone()).await?;

        if new_attempts < 3 {
            // Auto-retry: clear the checkpoint so the next execute() reruns the step.
            ctx.clear_step("validate_compile").await?;
            return Ok(StageOutcome::next_with_clear(
                CodingStage::Validate,
                vec![CodingStage::Validate],
            ));
        }

        // Exhausted automatic retries — ask the user what to do.
        let case_key = ctx.case.case_key.clone();
        tracing::warn!(
            attempts = new_attempts,
            errors = %errors_summary,
            "Validation failed after max auto-retries; waiting for user decision"
        );

        Ok(StageOutcome::waiting(vec![PollPredicate {
            resource_type: "user_response".to_string(),
            resource_id: case_key,
            step_name: "validate_user_decision".to_string(),
            intent_desc: Some(format!(
                "Compilation failed after {new_attempts} attempts. Errors:\n{errors_summary}\n\n\
                Please reply with one of:\n\
                - Instructions to fix specific issues (the workflow will retry)\n\
                - \"continue\" to proceed to review despite errors\n\
                - \"abort\" to stop the workflow"
            )),
        }]))
    }
}
