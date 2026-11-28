use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::state::JobTelemetry;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueTaskStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueuedJobSpec {
    pub session_id: String,
    #[serde(default)]
    pub photo_name: Option<String>,
    #[serde(default)]
    pub task_label: Option<String>,
    #[serde(default)]
    pub task_type: Option<String>, // "erase" | "local_edit" | "fullframe_edit" | "flatten_bg" | "harmonize"
    #[serde(default)]
    pub sample_id: Option<String>,
    #[serde(default)]
    pub mask_base64: Option<String>,
    #[serde(default)]
    pub ref_image_base64: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub erase_engine: Option<String>,
    #[serde(default)]
    pub mask_render_mode: Option<String>,
    #[serde(default)]
    pub protect_foreground: Option<bool>,
    #[serde(default)]
    pub harmonize_pass: Option<bool>,
    #[serde(default)]
    pub harmonize_prompt: Option<String>,
    #[serde(default)]
    pub core_erode_px: Option<u32>,
    #[serde(default)]
    pub matting_model: Option<String>,
    #[serde(default)]
    pub ref_lora_mode: Option<String>,
    #[serde(default)]
    pub enable_consistency_lora: Option<bool>,
    #[serde(default)]
    pub consistency_weight: Option<f32>,
    #[serde(default)]
    pub enable_noise_mask: Option<bool>,
    #[serde(default)]
    pub color_restore_strength: Option<f32>,
    #[serde(default)]
    pub context_multiplier: Option<f32>,
    #[serde(default)]
    pub min_crop_size: Option<u32>,
    #[serde(default)]
    pub max_infer_size: Option<u32>,
    #[serde(default)]
    pub feather_px: Option<u32>,
    #[serde(default)]
    pub feather_mode: Option<String>,
    #[serde(default)]
    pub fill_mask_holes: Option<bool>,
    #[serde(default)]
    pub preserve_grain: Option<bool>,
    #[serde(default)]
    pub enable_hd_restore: Option<bool>,
    #[serde(default)]
    pub target_output_w: Option<u32>,
    #[serde(default)]
    pub target_output_h: Option<u32>,
    #[serde(default)]
    pub pre_cropped: Option<bool>,
    #[serde(default)]
    pub erase_weight: Option<f32>,
    #[serde(default)]
    pub dilate_px: Option<u32>,
    #[serde(default)]
    pub stroke_w: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueTaskView {
    pub id: String,
    pub session_id: String,
    pub photo_name: String,
    pub task_type: String,
    pub task_label: String,
    pub status: QueueTaskStatus,
    pub progress: f32,
    pub step: Option<u32>,
    pub total_steps: Option<u32>,
    pub stage: Option<String>,
    pub error: Option<String>,
    pub upstream_job_id: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub telemetry: Option<JobTelemetry>,
}

#[derive(Debug, Clone)]
pub struct QueueTaskEntry {
    pub view: QueueTaskView,
    pub spec: QueuedJobSpec,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueueCounts {
    pub running: usize,
    pub queued: usize,
    pub done: usize,
    pub failed: usize,
    pub total: usize,
}

pub struct TaskQueueStore {
    tasks: VecDeque<QueueTaskEntry>,
    max_history: usize,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn task_type_label(task_type: &str) -> String {
    match task_type {
        "local_edit" => "局部重绘".to_string(),
        "fullframe_edit" => "整图编辑".to_string(),
        "flatten_bg" => "背景展平".to_string(),
        "harmonize" => "光影融合".to_string(),
        _ => "AI 移除".to_string(),
    }
}

impl TaskQueueStore {
    pub fn new() -> Self {
        Self {
            tasks: VecDeque::new(),
            max_history: 120,
        }
    }

    pub fn enqueue(&mut self, spec: QueuedJobSpec) -> QueueTaskView {
        let now = now_ms();
        let id = format!("q_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let task_type = spec
            .task_type
            .clone()
            .unwrap_or_else(|| "erase".to_string())
            .to_ascii_lowercase();
        let photo_name = spec
            .photo_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Session-{}", &spec.session_id[..spec.session_id.len().min(6)]));
        let label = spec
            .task_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| task_type_label(&task_type));

        let view = QueueTaskView {
            id,
            session_id: spec.session_id.clone(),
            photo_name,
            task_type,
            task_label: label,
            status: QueueTaskStatus::Queued,
            progress: 0.0,
            step: None,
            total_steps: None,
            stage: Some("排队等待中...".to_string()),
            error: None,
            upstream_job_id: None,
            created_at_ms: now,
            updated_at_ms: now,
            telemetry: None,
        };
        self.tasks.push_front(QueueTaskEntry {
            view: view.clone(),
            spec,
        });
        while self.tasks.len() > self.max_history {
            if let Some(last) = self.tasks.back() {
                if matches!(
                    last.view.status,
                    QueueTaskStatus::Completed
                        | QueueTaskStatus::Failed
                        | QueueTaskStatus::Cancelled
                ) {
                    self.tasks.pop_back();
                    continue;
                }
            }
            break;
        }
        view
    }

    pub fn claim_next_queued(&mut self) -> Option<(String, QueuedJobSpec)> {
        // FIFO: scan from back (oldest queued) to front
        for entry in self.tasks.iter_mut().rev() {
            if entry.view.status == QueueTaskStatus::Queued {
                entry.view.status = QueueTaskStatus::Running;
                entry.view.progress = 0.05;
                entry.view.error = None;
                entry.view.updated_at_ms = now_ms();
                return Some((entry.view.id.clone(), entry.spec.clone()));
            }
        }
        None
    }

    pub fn set_upstream_job(&mut self, task_id: &str, upstream_id: String) {
        if let Some(entry) = self.tasks.iter_mut().find(|e| e.view.id == task_id) {
            entry.view.upstream_job_id = Some(upstream_id);
            entry.view.updated_at_ms = now_ms();
        }
    }

    pub fn update_progress(
        &mut self,
        task_id: &str,
        progress: f32,
        step: Option<u32>,
        total_steps: Option<u32>,
        stage: Option<String>,
    ) {
        if let Some(entry) = self.tasks.iter_mut().find(|e| e.view.id == task_id) {
            if entry.view.status == QueueTaskStatus::Running {
                entry.view.progress = progress.clamp(0.0, 0.99);
                entry.view.step = step;
                entry.view.total_steps = total_steps;
                if stage.is_some() {
                    entry.view.stage = stage;
                }
                entry.view.updated_at_ms = now_ms();
            }
        }
    }

    pub fn mark_completed(&mut self, task_id: &str, telemetry: Option<JobTelemetry>) {
        if let Some(entry) = self.tasks.iter_mut().find(|e| e.view.id == task_id) {
            entry.view.status = QueueTaskStatus::Completed;
            entry.view.progress = 1.0;
            entry.view.stage = Some("推理完成".to_string());
            entry.view.error = None;
            entry.view.telemetry = telemetry;
            entry.view.updated_at_ms = now_ms();
        }
    }

    pub fn mark_failed(&mut self, task_id: &str, err: String) {
        if let Some(entry) = self.tasks.iter_mut().find(|e| e.view.id == task_id) {
            if entry.view.status != QueueTaskStatus::Cancelled {
                entry.view.status = QueueTaskStatus::Failed;
                entry.view.error = Some(err);
                entry.view.updated_at_ms = now_ms();
            }
        }
    }

    pub fn cancel(&mut self, task_id: &str) -> Option<(QueueTaskView, Option<String>)> {
        let entry = self.tasks.iter_mut().find(|e| e.view.id == task_id)?;
        let upstream = entry.view.upstream_job_id.clone();
        if matches!(
            entry.view.status,
            QueueTaskStatus::Queued | QueueTaskStatus::Running
        ) {
            entry.view.status = QueueTaskStatus::Cancelled;
            entry.view.error = Some("已手动取消".to_string());
            entry.view.updated_at_ms = now_ms();
        }
        Some((entry.view.clone(), upstream))
    }

    pub fn is_cancelled(&self, task_id: &str) -> bool {
        self.tasks
            .iter()
            .find(|e| e.view.id == task_id)
            .map(|e| e.view.status == QueueTaskStatus::Cancelled)
            .unwrap_or(true)
    }

    pub fn retry(&mut self, task_id: &str) -> Option<QueueTaskView> {
        let entry = self.tasks.iter_mut().find(|e| e.view.id == task_id)?;
        entry.view.status = QueueTaskStatus::Queued;
        entry.view.progress = 0.0;
        entry.view.step = None;
        entry.view.total_steps = None;
        entry.view.stage = Some("排队等待中...".to_string());
        entry.view.error = None;
        entry.view.upstream_job_id = None;
        entry.view.telemetry = None;
        entry.view.updated_at_ms = now_ms();
        Some(entry.view.clone())
    }

    pub fn clear_finished(&mut self) -> usize {
        let before = self.tasks.len();
        self.tasks.retain(|e| {
            matches!(
                e.view.status,
                QueueTaskStatus::Queued | QueueTaskStatus::Running
            )
        });
        before - self.tasks.len()
    }

    pub fn snapshot(&self) -> (QueueCounts, Vec<QueueTaskView>) {
        let mut running = 0;
        let mut queued = 0;
        let mut done = 0;
        let mut failed = 0;
        let views: Vec<QueueTaskView> = self
            .tasks
            .iter()
            .map(|e| {
                match e.view.status {
                    QueueTaskStatus::Running => running += 1,
                    QueueTaskStatus::Queued => queued += 1,
                    QueueTaskStatus::Completed => done += 1,
                    QueueTaskStatus::Failed => failed += 1,
                    QueueTaskStatus::Cancelled => {}
                }
                e.view.clone()
            })
            .collect();
        (
            QueueCounts {
                running,
                queued,
                done,
                failed,
                total: views.len(),
            },
            views,
        )
    }
}
