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
use crate::stages::{CodingStage, prompts::analyze_system_prompt};

pub struct AnalyzeStage {
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
}

impl AnalyzeStage {
    pub fn new(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self { llm, tools }
    }
}

#[async_trait]
impl StageBase<CodingStage> for AnalyzeStage {
    fn stage_key(&self) -> CodingStage { CodingStage::Analyze }

    fn step_keys(&self) -> &[&str] {
        &["analyze_codebase", "analyze_requirements"]
    }

    async fn execute(&self, ctx: &mut WorkflowContext) -> Result<StageOutcome<CodingStage>> {
        // Read inputs
        let task = ctx.case.resource_data
            .as_ref()
            .and_then(|d| d["task"].as_str())
            .unwrap_or("No task provided")
            .to_string();

        // Read any previous user responses (for Q&A rounds)
        let user_responses: Vec<String> = ctx
            .get_state("analyze_user_responses", Vec::<String>::new())
            .await?;

        // Step 1: Explore the existing codebase with tools
        let llm = self.llm.clone();
        let tools = self.tools.clone();
        let task_clone = task.clone();
        let codebase_summary = ctx.tool_step(
            "analyze_codebase",
            &*llm,
            &tools,
            LlmRequest {
                model: String::new(),
                system_prompt: Some(analyze_system_prompt()),
                messages: vec![LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Task: {task_clone}\n\nFirst, explore the existing project at /home/desico/code/coder_rust using read_file and run_shell tools. Read Cargo.toml, list src/, and read any existing source files. Then summarize what already exists in the project that is relevant to this task. Output a plain text summary."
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

        // Step 2: Analyze requirements with LLM
        let llm2 = self.llm.clone();
        let codebase_text = codebase_summary.final_text.clone();
        let responses_text = if user_responses.is_empty() {
            String::new()
        } else {
            format!("\n\nPrevious clarifications from user:\n{}", user_responses.join("\n"))
        };

        let analysis_json_str = ctx.step("analyze_requirements", move |_ctx| async move {
            let user_msg = format!(
                "Task: {task}\n\nExisting project context:\n{codebase_text}{responses_text}\n\nAnalyze the requirements and output a JSON object with these exact fields:\n{{\n  \"needs_clarification\": bool,\n  \"questions\": [\"question1\", ...],  // empty if needs_clarification is false\n  \"description_summary\": \"...\",\n  \"features_needed\": [\"stages\", \"tools\", \"child_workflows\", \"polling\", \"retries\", \"managed_conversation\", \"streaming\", \"observer\"],  // only the ones needed\n  \"stages_identified\": [\"stage_name\", ...],\n  \"tools_identified\": [\"tool_name\", ...],\n  \"llm_usage_patterns\": \"...\",\n  \"data_model\": \"...\",\n  \"existing_code_notes\": \"...\"\n}}\nOutput ONLY valid JSON, no markdown fences."
            );
            let resp = llm2.complete(LlmRequest {
                model: String::new(),
                system_prompt: Some(analyze_system_prompt()),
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
        let analysis: JsonValue = serde_json::from_str(&analysis_json_str)
            .unwrap_or_else(|_| json!({"needs_clarification": false, "raw": analysis_json_str}));

        if analysis["needs_clarification"].as_bool().unwrap_or(false) {
            let questions = analysis["questions"].clone();
            ctx.set_state("pending_questions", questions).await?;
            ctx.set_state("analyze_partial_analysis", analysis).await?;
            // Clear the analyze_requirements checkpoint so we re-ask on resume
            ctx.clear_step("analyze_requirements").await?;
            return Ok(StageOutcome::waiting(vec![PollPredicate {
                resource_type: "user_response".to_string(),
                resource_id: ctx.case.case_key.clone(),
                step_name: "analyze_clarify".to_string(),
                intent_desc: Some("User answers to analysis clarification questions".to_string()),
            }]));
        }

        ctx.set_state("analysis", analysis).await?;
        Ok(StageOutcome::next(CodingStage::Architect))
    }
}
