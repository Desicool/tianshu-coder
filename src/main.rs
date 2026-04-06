mod tools;
mod workflows;
mod stages;

use std::{io::Write, sync::Arc, time::Duration};
use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{json, Value as JsonValue};
use tianshu::{
    case::{Case, ExecutionState},
    engine::{shutdown_signal, SchedulerEnvironment, SchedulerV2, TickResult},
    poll::ResourceFetcher,
    registry::WorkflowRegistry,
    store::{CaseStore, InMemoryCaseStore, InMemoryStateStore, StateStore},
    tool::ToolRegistry,
};
use tianshu_llm_openai::OpenAiProvider;
use tianshu_observe::InMemoryObserver;

use crate::tools::{ReadFileTool, ShellTool, WriteFileTool};
use crate::workflows::CodingMetaWorkflow;

// ── ResourceFetcher: returns resource_data when user_responses is non-empty ──

struct CaseResourceFetcher {
    case_store: Arc<dyn CaseStore>,
}

#[async_trait]
impl ResourceFetcher for CaseResourceFetcher {
    async fn fetch(&self, resource_type: &str, resource_id: &str) -> Result<Option<JsonValue>> {
        if resource_type != "user_response" {
            return Ok(None);
        }
        let Some(case) = self.case_store.get_by_key(resource_id).await? else {
            return Ok(None);
        };
        let has_response = case
            .resource_data
            .as_ref()
            .and_then(|d| d["user_responses"].as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false);
        if has_response {
            Ok(case.resource_data)
        } else {
            Ok(None)
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    // ── CLI args ──
    let task = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "Build a hello world tianshu workflow".to_string());
    let output_dir = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "./generated_workflow".to_string());

    let session_id = "coding-session-1".to_string();

    // ── Infrastructure ──
    let api_key = std::env::var("OPENAI_API_KEY")
        .unwrap_or_else(|_| "sk-placeholder".to_string());
    let llm = Arc::new(OpenAiProvider::new(&api_key, "gpt-4o"));

    let mut tool_registry = ToolRegistry::new();
    tool_registry.register(ShellTool);
    tool_registry.register(ReadFileTool);
    tool_registry.register(WriteFileTool);
    let tools = Arc::new(tool_registry);

    let case_store: Arc<dyn CaseStore> = Arc::new(InMemoryCaseStore::default());
    let state_store: Arc<dyn StateStore> = Arc::new(InMemoryStateStore::default());
    let observer = Arc::new(InMemoryObserver::new());

    // ── WorkflowRegistry ──
    let mut wf_registry = WorkflowRegistry::new();
    let (llm2, tools2) = (llm.clone(), tools.clone());
    wf_registry.register("coding_meta", move |_case: Case| {
        Box::new(CodingMetaWorkflow::new(llm2.clone(), tools2.clone()))
    });

    // ── Bootstrap initial case ──
    let mut case = Case::new(
        format!("coding-meta-{}", Utc::now().timestamp_millis()),
        session_id.clone(),
        "coding_meta".to_string(),
    );
    case.resource_data = Some(json!({ "task": task, "output_dir": output_dir }));
    case_store.upsert(&case).await?;

    tracing::info!("Starting CodingMetaWorkflow");
    tracing::info!("Task: {}", task);
    tracing::info!("Output: {}", output_dir);
    tracing::info!("Session: {}", session_id);

    // ── Background scheduler task ──
    let case_store_bg = case_store.clone();
    let state_store_bg = state_store.clone();
    let observer_bg = observer.clone();
    let session_id_bg = session_id.clone();
    let wf_registry = Arc::new(wf_registry);
    let wf_registry_bg = wf_registry.clone();

    let scheduler_handle = tokio::spawn(async move {
        let mut scheduler = SchedulerV2::new();
        scheduler.set_observer(observer_bg);
        let shutdown = shutdown_signal();

        loop {
            let cases = case_store_bg.get_by_session(&session_id_bg).await?;
            let mut env = SchedulerEnvironment::from_session_id(&session_id_bg, cases);
            let fetcher = CaseResourceFetcher {
                case_store: case_store_bg.clone(),
            };

            match scheduler
                .tick(
                    &mut env,
                    &wf_registry_bg,
                    case_store_bg.clone(),
                    state_store_bg.clone(),
                    Some(&fetcher),
                    Some(&shutdown),
                )
                .await?
            {
                TickResult::ShutdownRequested => break,
                TickResult::Idle => tokio::time::sleep(Duration::from_millis(200)).await,
                TickResult::Executed => {}
            }
        }
        Ok::<(), anyhow::Error>(())
    });

    // ── Main stdin Q&A loop ──
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;

        let cases = case_store.get_by_session(&session_id).await?;

        for case in &cases {
            if case.execution_state != ExecutionState::Waiting {
                continue;
            }

            // Skip if we already wrote answers but scheduler hasn't consumed them yet
            let already_answered = case
                .resource_data
                .as_ref()
                .and_then(|d| d["user_responses"].as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if already_answered {
                continue;
            }

            // Read pending_questions from state store
            let Some(entry) = state_store.get(&case.case_key, "pending_questions").await? else {
                continue;
            };
            let questions: Vec<String> =
                serde_json::from_str(&entry.data).unwrap_or_default();
            if questions.is_empty() {
                continue;
            }

            // Print and prompt
            println!("\n[Workflow paused — clarification needed]");
            for (i, q) in questions.iter().enumerate() {
                println!("  {}. {}", i + 1, q);
            }
            print!("> ");
            std::io::stdout().flush()?;
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            let answer = line.trim().to_string();

            // Write answer back into resource_data["user_responses"]
            let mut updated = case.clone();
            let mut rd = updated.resource_data.clone().unwrap_or(json!({}));
            let mut arr = rd["user_responses"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            arr.push(json!(answer));
            rd["user_responses"] = json!(arr);
            updated.resource_data = Some(rd);
            updated.updated_at = Utc::now();
            case_store.upsert(&updated).await?;

            println!("Answer recorded. Resuming on next tick...");
        }

        // Print status of finished cases
        for case in &cases {
            if case.execution_state == ExecutionState::Finished {
                if let (Some(t), Some(d)) = (&case.finished_type, &case.finished_description) {
                    if t != "printed" {
                        println!("\n=== Result ({t}) ===\n{d}");
                        // Mark as printed to avoid re-printing (use a local set in practice)
                    }
                }
            }
        }

        let all_done = !cases.is_empty()
            && cases
                .iter()
                .all(|c| c.execution_state == ExecutionState::Finished);
        if all_done {
            println!("\nAll workflows finished. Steps executed: {}", observer.step_records().len());
            break;
        }
    }

    scheduler_handle.await??;
    Ok(())
}
