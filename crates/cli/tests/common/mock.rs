use super::*;

/// Deterministic offline Mock LLM script builder consumed via `--mock-script`.
pub struct MockScriptBuilder {
    turns: Vec<Value>,
}

impl MockScriptBuilder {
    pub fn new() -> Self {
        Self { turns: Vec::new() }
    }

    pub fn push_text(mut self, role: &str, text: &str) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "response",
            "response": {
                "model": "mock-model",
                "content": text,
                "reasoning_content": null,
                "tool_calls": [],
                "usage": {
                    "input_tokens": 20,
                    "output_tokens": 12,
                    "cached_tokens": 8,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": 0
                },
                "finish_reason": "stop"
            }
        }));
        self
    }

    pub fn push_tool_calls(mut self, role: &str, content: &str, tool_calls: Vec<Value>) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "response",
            "response": {
                "model": "mock-model",
                "content": content,
                "reasoning_content": null,
                "tool_calls": tool_calls,
                "usage": {
                    "input_tokens": 30,
                    "output_tokens": 18,
                    "cached_tokens": 16,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": 4
                },
                "finish_reason": "tool_calls"
            }
        }));
        self
    }

    pub fn push_usage_text(
        mut self,
        role: &str,
        model: &str,
        text: &str,
        reasoning: Option<&str>,
        tokens: (u64, u64, u64),
    ) -> Self {
        let (input_tokens, output_tokens, reasoning_tokens) = tokens;
        self.turns.push(json!({
            "role": role,
            "action": "response",
            "response": {
                "model": model,
                "content": text,
                "reasoning_content": reasoning,
                "tool_calls": [],
                "usage": {
                    "input_tokens": input_tokens,
                    "output_tokens": output_tokens,
                    "cached_tokens": 0,
                    "cache_creation_tokens": 0,
                    "reasoning_tokens": reasoning_tokens
                },
                "finish_reason": "stop"
            }
        }));
        self
    }

    pub fn push_transient_error(mut self, role: &str, code: u16, msg: &str) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "error",
            "error": {
                "kind": if code == 429 { "transient_rate_limit" } else { "transient_unavailable" },
                "code": code,
                "message": format!("[transient:{code}] {msg}")
            }
        }));
        self
    }

    pub fn push_permanent_error(mut self, role: &str, msg: &str) -> Self {
        self.turns.push(json!({
            "role": role,
            "action": "error",
            "error": {
                "kind": "permanent",
                "message": format!("[permanent] {msg}")
            }
        }));
        self
    }

    pub fn build(&self) -> Value {
        json!({
            "schema_version": 1,
            "turns": self.turns,
        })
    }

    pub fn write_to(&self, dir: &TestDir, rel: &str) -> PathBuf {
        let json_str = serde_json::to_string_pretty(&self.build()).expect("serialize mock script");
        dir.write_file(rel, &json_str)
    }
}

pub fn tool_call(call_id: &str, name: &str, arguments: Value) -> Value {
    json!({
        "call_id": call_id,
        "name": name,
        "arguments": arguments,
    })
}

/// Specification for a single task inside `EvalSuiteBuilder`.
pub struct EvalTaskSpec<'a> {
    pub id: &'a str,
    pub profile: &'a str,
    pub model_profile: &'a str,
    pub prompt: &'a str,
    pub mock_script: &'a Path,
    pub repeats: usize,
    pub required_files: &'a [&'a str],
}

/// Offline evaluation suite manifest builder for `qioqio-harness eval`.
pub struct EvalSuiteBuilder {
    suite_name: String,
    tasks: Vec<Value>,
}

impl EvalSuiteBuilder {
    pub fn new(suite_name: &str) -> Self {
        Self {
            suite_name: suite_name.to_owned(),
            tasks: Vec::new(),
        }
    }

    pub fn add_task(mut self, spec: EvalTaskSpec<'_>) -> Self {
        self.tasks.push(json!({
            "id": spec.id,
            "profile": spec.profile,
            "model_profile": spec.model_profile,
            "prompt": spec.prompt,
            "mock_script": spec.mock_script,
            "repeats": spec.repeats,
            "expected": {
                "must_pass_verification": true,
                "required_files": spec.required_files,
            }
        }));
        self
    }

    pub fn write_to(&self, dir: &TestDir, rel: &str) -> PathBuf {
        let doc = json!({
            "schema_version": 1,
            "suite_name": self.suite_name,
            "tasks": self.tasks,
        });
        let s = serde_json::to_string_pretty(&doc).expect("serialize eval suite");
        dir.write_file(rel, &s)
    }
}
