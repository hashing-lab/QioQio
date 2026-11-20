//! qioqio-gateway：本地网关，把 agent CLI 的请求路由到配置的上游。
//!
//! 对应 Python MVP 的 `gateway/` 模块。骨架阶段先落路由表模型。

/// 一条路由规则：agent 标识 → 上游地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// agent 名称，例如 `claude`、`codex`。
    pub agent: String,
    /// 上游 base URL。
    pub upstream: String,
}

/// 路由表。
#[derive(Debug, Default)]
pub struct RouteTable {
    routes: Vec<Route>,
}

impl RouteTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// 添加或覆盖同 agent 的路由。
    pub fn set(&mut self, agent: impl Into<String>, upstream: impl Into<String>) {
        let route = Route {
            agent: agent.into(),
            upstream: upstream.into(),
        };
        match self.routes.iter_mut().find(|r| r.agent == route.agent) {
            Some(existing) => *existing = route,
            None => self.routes.push(route),
        }
    }

    pub fn get(&self, agent: &str) -> Option<&Route> {
        self.routes.iter().find(|r| r.agent == agent)
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_overwrites_same_agent() {
        let mut table = RouteTable::new();
        table.set("claude", "http://a");
        table.set("claude", "http://b");
        assert_eq!(table.len(), 1);
        assert_eq!(table.get("claude").unwrap().upstream, "http://b");
    }
}
