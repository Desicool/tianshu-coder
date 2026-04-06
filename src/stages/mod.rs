use std::collections::HashMap;
use std::sync::Arc;
use tianshu::{
    stage::{StageBase, StageKey},
    tool::ToolRegistry,
    llm::LlmProvider,
};

// Re-export stage modules
pub mod analyze;
pub mod architect;
pub mod implement;
pub mod validate;
pub mod review;
pub mod prompts;

// Re-export stage structs for convenience
pub use analyze::AnalyzeStage;
pub use architect::ArchitectStage;
pub use implement::ImplementStage;
pub use validate::ValidateStage;
pub use review::ReviewStage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodingStage {
    Analyze,
    Architect,
    Implement,
    Validate,
    Review,
}

impl StageKey for CodingStage {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Analyze => "analyze",
            Self::Architect => "architect",
            Self::Implement => "implement",
            Self::Validate => "validate",
            Self::Review => "review",
        }
    }
}

/// Build the full stage registry, injecting LLM + tools into every stage.
pub fn build_stage_registry(
    llm: Arc<dyn LlmProvider>,
    tools: Arc<ToolRegistry>,
) -> HashMap<CodingStage, Box<dyn StageBase<CodingStage>>> {
    let mut registry: HashMap<CodingStage, Box<dyn StageBase<CodingStage>>> = HashMap::new();
    registry.insert(CodingStage::Analyze,    Box::new(AnalyzeStage::new(llm.clone(), tools.clone())));
    registry.insert(CodingStage::Architect,  Box::new(ArchitectStage::new(llm.clone(), tools.clone())));
    registry.insert(CodingStage::Implement,  Box::new(ImplementStage::new(llm.clone(), tools.clone())));
    registry.insert(CodingStage::Validate,   Box::new(ValidateStage::new(llm.clone(), tools.clone())));
    registry.insert(CodingStage::Review,     Box::new(ReviewStage::new(llm.clone(), tools.clone())));
    registry
}
