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
use crate::stages::{CodingStage, prompts::architect_system_prompt};

pub struct ArchitectStage {
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
}

impl ArchitectStage {
    pub fn new(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self { llm, tools }
    }
}

#[async_trait]
impl StageBase<CodingStage> for ArchitectStage {
    fn stage_key(&self) -> CodingStage { CodingStage::Architect }

    fn step_keys(&self) -> &[&str] {
        &["architect_explore", "architect_design"]
    }

    async fn execute(&self, ctx: &mut WorkflowContext) -> Result<StageOutcome<CodingStage>> {
        // Read analysis from the previous stage
        let analysis: JsonValue = ctx
            .get_state("analysis", json!({}))
            .await?;

        // Read any previous user responses (for Q&A rounds)
        let user_responses: Vec<String> = ctx
            .get_state("architect_user_responses", Vec::<String>::new())
            .await?;

        // Step 1: Explore files identified in the analysis with tools
        let llm = self.llm.clone();
        let tools = self.tools.clone();
        let analysis_clone = analysis.clone();
        let explore_summary = ctx.tool_step(
            "architect_explore",
            &*llm,
            &tools,
            LlmRequest {
                model: String::new(),
                system_prompt: Some(architect_system_prompt()),
                messages: vec![LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Analysis from the previous stage:\n{analysis_clone}\n\nExplore the existing project at /home/desico/code/coder_rust. Read Cargo.toml, list all source files, and read the files most relevant to the stages and tools identified in the analysis. Produce a plain text summary of what exists and what will need to be created or modified."
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                }],
                temperature: Some(0.2),
                max_tokens: None,
                tools: Some(tools.to_llm_tools()),
            },
            &ToolLoopConfig { max_rounds: 10, max_concurrency: 1 },
        ).await?;

        // Step 2: Produce architecture JSON
        let llm2 = self.llm.clone();
        let explore_text = explore_summary.final_text.clone();
        let responses_text = if user_responses.is_empty() {
            String::new()
        } else {
            format!("\n\nPrevious clarifications from user:\n{}", user_responses.join("\n"))
        };

        let arch_json_str = ctx.step("architect_design", move |_ctx| async move {
            let user_msg = format!(
                "Analysis:\n{analysis}\n\nProject exploration summary:\n{explore_text}{responses_text}\n\nDesign the complete architecture and output a JSON object with these exact fields:\n{{\n  \"needs_clarification\": bool,\n  \"questions\": [\"question1\", ...],\n  \"stage_enum\": \"description of the stage enum and its variants\",\n  \"stage_transitions\": {{\n    \"stage_name\": {{\n      \"next\": \"next_stage_name or null\",\n      \"step_keys\": [\"step1\", \"step2\"],\n      \"description\": \"what this stage does\"\n    }}\n  }},\n  \"tools\": [\n    {{\n      \"name\": \"tool_name\",\n      \"description\": \"what the tool does\",\n      \"safety\": \"ReadOnly or Exclusive\",\n      \"parameters_schema_outline\": \"brief description of input parameters\",\n      \"implementation_notes\": \"how to implement it\"\n    }}\n  ],\n  \"data_types\": [\n    {{\n      \"name\": \"TypeName\",\n      \"fields\": \"field descriptions\",\n      \"purpose\": \"what it is used for\"\n    }}\n  ],\n  \"file_layout\": {{\n    \"src/main.rs\": \"purpose of this file\",\n    \"src/stages/mod.rs\": \"purpose of this file\"\n  }},\n  \"cargo_dependencies\": {{\n    \"crate_name\": \"version\"\n  }},\n  \"existing_code_to_reuse\": [\"path: description of what to reuse\"],\n  \"implementation_notes\": \"any additional notes for the implementation stage\"\n}}\nOutput ONLY valid JSON, no markdown fences."
            );
            let resp = llm2.complete(LlmRequest {
                model: String::new(),
                system_prompt: Some(architect_system_prompt()),
                messages: vec![LlmMessage {
                    role: "user".to_string(),
                    content: user_msg,
                    tool_calls: None,
                    tool_call_id: None,
                }],
                temperature: Some(0.2),
                max_tokens: None,
                tools: None,
            }).await?;
            Ok(resp.content)
        }).await?;

        // Parse and check needs_clarification
        let architecture: JsonValue = serde_json::from_str(&arch_json_str)
            .unwrap_or_else(|_| json!({"needs_clarification": false, "raw": arch_json_str}));

        if architecture["needs_clarification"].as_bool().unwrap_or(false) {
            let questions = architecture["questions"].clone();
            ctx.set_state("pending_questions", questions).await?;
            ctx.set_state("architect_partial_architecture", architecture).await?;
            // Clear the architect_design checkpoint so we re-run on resume
            ctx.clear_step("architect_design").await?;
            return Ok(StageOutcome::waiting(vec![PollPredicate {
                resource_type: "user_response".to_string(),
                resource_id: ctx.case.case_key.clone(),
                step_name: "architect_clarify".to_string(),
                intent_desc: Some("User answers to architecture clarification questions".to_string()),
            }]));
        }

        ctx.set_state("architecture", architecture).await?;
        Ok(StageOutcome::next(CodingStage::Implement))
    }
}
