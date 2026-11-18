//! 工具（文档 01：工具用 rmcp 接入，全是我们写的；M1 起经 `podman exec` 在容器里执行）。
//!
//! M0 只做「内部」工具：改文件。覆盖写是幂等的，重做没有代价。

use anyhow::{Context, Result, bail};
use harness_protocol::SideEffectClass;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn side_effect(&self) -> SideEffectClass;
    fn execute(&self, args: &Value, workspace: &Path) -> Result<Value>;
}

pub struct WriteFileTool;

impl Tool for WriteFileTool {
    fn name(&self) -> &'static str {
        "write_file"
    }
    fn side_effect(&self) -> SideEffectClass {
        SideEffectClass::Internal
    }
    fn execute(&self, args: &Value, workspace: &Path) -> Result<Value> {
        let rel = args
            .get("path")
            .and_then(Value::as_str)
            .context("write_file: missing `path`")?;
        let content = args
            .get("content")
            .and_then(Value::as_str)
            .context("write_file: missing `content`")?;
        if rel.starts_with('/') || rel.contains("..") {
            bail!("write_file: path escapes workspace: {rel}");
        }
        let dest = workspace.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // 覆盖写 = 幂等；恢复时重做不会改变结果
        std::fs::write(&dest, content)?;

        // 可观测的副作用计数，供 M0 验收测试核对「不重复执行」。
        let key = args
            .get("intent_key")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(workspace.join("effects.log"))?;
        writeln!(f, "{key} write_file {}", dest.display())?;
        f.sync_all()?;
        Ok(json!({ "path": rel, "bytes": content.len() }))
    }
}

pub fn registry() -> BTreeMap<&'static str, Box<dyn Tool>> {
    let mut m: BTreeMap<&'static str, Box<dyn Tool>> = BTreeMap::new();
    m.insert("write_file", Box::new(WriteFileTool));
    m
}
