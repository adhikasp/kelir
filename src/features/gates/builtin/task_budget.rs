//! A delivery target for self-contained tasks. Only the caller enforces timeouts.
use super::super::{BuiltinGate, Context};
use super::{Event, GateAnswer, GateCtx, GateInput};

pub(crate) fn seconds(options: &toml::Table) -> Result<i64, String> {
    options
        .get("seconds")
        .and_then(toml::Value::as_integer)
        .filter(|n| *n > 0)
        .ok_or_else(|| "`seconds` must be a positive integer".into())
}

pub struct TaskBudget(pub i64);

impl BuiltinGate for TaskBudget {
    fn events(&self) -> &[Event] {
        &[Event::PromptSubmit]
    }

    fn run<'a>(
        &'a mut self,
        _input: &'a GateInput,
        ctx: &'a GateCtx<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<GateAnswer, String>> + Send + 'a>>
    {
        Box::pin(async move {
            let steps = ctx
                .config
                .max_steps
                .map_or_else(String::new, |cap| format!(", {cap} model steps"));
            let text = format!(
                "Run budget: {} seconds{steps}. Implement the simplest solution consistent \
                 with the supplied examples early. Work within the task directory and scratch \
                 space. Do not search for hidden tests or reference answers. Use scratch for \
                 builds and temporary files. Preserve precision unless asked to round. \
                 Test the saved result against the requested format, order and values. \
                 Check that only requested artifacts were added. Fix failures, then finish \
                 promptly without repeating successful checks.",
                self.0
            );
            Ok(GateAnswer {
                context: Some(Context {
                    kind: "gate".into(),
                    text,
                }),
                ..GateAnswer::allow()
            })
        })
    }
}
