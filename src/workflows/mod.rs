use anyhow::Result;
use async_trait::async_trait;
use std::sync::Arc;
use tianshu::{
    context::WorkflowContext,
    stage::run_stages,
    tool::ToolRegistry,
    workflow::{BaseWorkflow, WorkflowResult},
    llm::LlmProvider,
};
use crate::stages::{CodingStage, build_stage_registry};

pub struct CodingMetaWorkflow {
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
}

impl CodingMetaWorkflow {
    pub fn new(llm: Arc<dyn LlmProvider>, tools: Arc<ToolRegistry>) -> Self {
        Self { llm, tools }
    }
}

#[async_trait]
impl BaseWorkflow for CodingMetaWorkflow {
    async fn run(&self, ctx: &mut WorkflowContext) -> Result<WorkflowResult> {
        let registry = build_stage_registry(self.llm.clone(), self.tools.clone());
        run_stages(ctx, CodingStage::Analyze, &registry).await
    }
}
