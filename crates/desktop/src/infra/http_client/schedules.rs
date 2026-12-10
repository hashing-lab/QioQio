//! Persisted schedules and desktop dispatch leases.

use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use super::AgentHttpClient;

impl AgentHttpClient {
    /// Lists persisted scheduled tasks and recent run records from `qioqiod` (`GET /api/schedules`).
    pub async fn list_schedules(&self) -> Result<qioqio_contract::SchedulesSnapshot> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let url = format!("{}/api/schedules", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.get(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("GET {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("GET", "/api/schedules", status, elapsed, "failed");
            return Err(anyhow!("GET /api/schedules returned HTTP {status}: {err_text}"));
        }
        let snap: qioqio_contract::SchedulesSnapshot =
            resp.json().await.context("parse /api/schedules response")?;
        self.push_trace(
            "GET",
            "/api/schedules",
            status,
            elapsed,
            &format!("{} schedules", snap.schedules.len()),
        );
        Ok(snap)
    }

    /// Creates a new scheduled task in `qioqiod` (`POST /api/schedules`).
    pub async fn create_schedule(
        &self,
        req: &qioqio_contract::CreateScheduleRequest,
    ) -> Result<qioqio_contract::ScheduledTask> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let url = format!("{}/api/schedules", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", "/api/schedules", status, elapsed, "failed");
            return Err(anyhow!("POST /api/schedules returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse POST /api/schedules response")?;
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode created schedule")?;
        self.push_trace("POST", "/api/schedules", status, elapsed, &task.id);
        Ok(task)
    }

    /// Partially updates a scheduled task in `qioqiod` (`PATCH /api/schedules/{id}`).
    pub async fn update_schedule(
        &self,
        id: &str,
        req: &qioqio_contract::UpdateScheduleRequest,
    ) -> Result<qioqio_contract::ScheduledTask> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/schedules/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.patch(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("PATCH {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("PATCH", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("PATCH {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse PATCH /api/schedules response")?;
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode updated schedule")?;
        self.push_trace("PATCH", &endpoint, status, elapsed, &task.id);
        Ok(task)
    }

    /// Deletes a scheduled task from `qioqiod` (`DELETE /api/schedules/{id}`).
    pub async fn delete_schedule(&self, id: &str) -> Result<()> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/schedules/{id}");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.delete(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        self.push_trace("DELETE", &endpoint, status, elapsed, id);
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("DELETE {endpoint} returned HTTP {status}: {err_text}"));
        }
        Ok(())
    }

    /// Manually triggers a scheduled task in `qioqiod` (`POST /api/schedules/{id}/run`).
    pub async fn run_schedule_now(
        &self,
        id: &str,
    ) -> Result<(qioqio_contract::ScheduledTask, String)> {
        let cfg = self.require_gateway()?;
        let started = Instant::now();
        let endpoint = format!("/api/schedules/{id}/run");
        let url = format!("{}{endpoint}?source=desktop", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        let elapsed = started.elapsed().as_millis() as u64;
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            self.push_trace("POST", &endpoint, status, elapsed, "failed");
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /run response")?;
        let dispatched_by = body
            .get("dispatchedBy")
            .and_then(Value::as_str)
            .unwrap_or("qioqiod")
            .to_owned();
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode triggered schedule")?;
        self.push_trace("POST", &endpoint, status, elapsed, &dispatched_by);
        Ok((task, dispatched_by))
    }

    /// Reports completion of a Desktop-dispatched scheduled run back to `qioqiod`.
    pub async fn report_schedule_run(
        &self,
        id: &str,
        req: &qioqio_contract::ReportScheduleRunRequest,
    ) -> Result<qioqio_contract::ScheduledTask> {
        let cfg = self.require_gateway()?;
        let endpoint = format!("/api/schedules/{id}/report");
        let url = format!("{}{endpoint}", cfg.base_url.trim_end_matches('/'));
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("POST {endpoint} returned HTTP {status}: {err_text}"));
        }
        let body: Value = resp.json().await.context("parse /report response")?;
        let task: qioqio_contract::ScheduledTask = serde_json::from_value(
            body.get("schedule").cloned().unwrap_or(body),
        )
        .context("decode reported schedule")?;
        Ok(task)
    }

    /// Sends Desktop client lease heartbeat and claims any due schedules owned by active threads.
    pub async fn claim_client_schedules(
        &self,
        req: &qioqio_contract::ClientLeaseRequest,
    ) -> Result<qioqio_contract::ClientLeaseResponse> {
        let cfg = self.require_gateway()?;
        let url = format!(
            "{}/api/schedules/client-lease",
            cfg.base_url.trim_end_matches('/')
        );
        let resp = self
            .auth_request(self.client.post(&url).json(req), &cfg)
            .send()
            .await
            .with_context(|| format!("POST {url} failed"))?;
        let status = resp.status().as_u16();
        if !resp.status().is_success() {
            let err_text = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "POST /api/schedules/client-lease returned HTTP {status}: {err_text}"
            ));
        }
        resp.json()
            .await
            .context("parse /api/schedules/client-lease response")
    }
}
