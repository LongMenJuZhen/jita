//! 工作区检查点（文档 02「每次工具调用结束时如何打检查点」/「还原」）。
//!
//! 1. 工具返回后、结果提交之前，用隐藏的 `GIT_INDEX_FILE`（不碰用户自己的
//!    index）把工作区写成一个 tree，得到 hash `T`；
//! 2. 把工具结果和 `workspace = T` 写进**同一个会话批次**，一次落盘天然原子；
//! 3. 接管时先把工作区检出到最近检查点的 `T`，再从对应的 seq 恢复 agent 循环。
//!
//! 浏览器状态用同样的绑定方式（hash `B` 写进同一批次），见 `docs/03-browser.md`；
//! 这里先提供通用的 `snapshot/restore/verify`，容器与 CDP 导出留到 M1 后续。

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Checkpointer {
    pub workspace: PathBuf,
    /// 放在会话目录而不是工作区内，避免被 `git add -A` 扫进快照
    pub index: PathBuf,
}

impl Checkpointer {
    pub fn new(workspace: &Path, session_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(workspace)?;
        std::fs::create_dir_all(session_dir)?;
        if !workspace.join(".git").exists() {
            let st = Command::new("git")
                .args(["init", "-q"])
                .current_dir(workspace)
                .status()
                .context("运行 git init")?;
            if !st.success() {
                bail!("git init 失败");
            }
        }
        Ok(Self {
            workspace: workspace.to_owned(),
            // 单写者模型：同一会话任一时刻只有一个进程写，用固定名即可，
            // 避免每次重启在会话目录里留下一个新的 index 文件。
            index: session_dir.join("harness-index"),
        })
    }

    /// 把当前工作区写成 tree，返回 hash `T`。
    pub fn snapshot(&self) -> Result<String> {
        let st = Command::new("git")
            .current_dir(&self.workspace)
            .env("GIT_INDEX_FILE", &self.index)
            .args(["add", "-A", "--", "."])
            .status()
            .context("运行 git add -A")?;
        if !st.success() {
            bail!("git add -A 失败");
        }
        let out = Command::new("git")
            .current_dir(&self.workspace)
            .env("GIT_INDEX_FILE", &self.index)
            .args(["write-tree"])
            .output()
            .context("运行 git write-tree")?;
        if !out.status.success() {
            bail!(
                "git write-tree 失败: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let tree = String::from_utf8(out.stdout)?.trim().to_owned();
        if tree.len() != 40 || !tree.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("非法的 tree hash: {tree}");
        }
        Ok(tree)
    }

    /// 把工作区**完整**还原到检查点 `T`（含删除检查点之后新增的文件）。
    pub fn restore(&self, tree: &str) -> Result<()> {
        for entry in std::fs::read_dir(&self.workspace)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy() == ".git" {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                std::fs::remove_dir_all(p)?;
            } else {
                std::fs::remove_file(p)?;
            }
        }
        let archive = Command::new("git")
            .current_dir(&self.workspace)
            .args(["archive", tree])
            .output()
            .context("运行 git archive")?;
        if !archive.status.success() {
            bail!(
                "git archive {tree} 失败: {}",
                String::from_utf8_lossy(&archive.stderr)
            );
        }
        let mut child = Command::new("tar")
            .args(["-x", "-C"])
            .arg(&self.workspace)
            .stdin(Stdio::piped())
            .spawn()
            .context("运行 tar")?;
        child
            .stdin
            .as_mut()
            .context("tar stdin")?
            .write_all(&archive.stdout)?;
        let st = child.wait()?;
        if !st.success() {
            bail!("tar 解包失败");
        }
        Ok(())
    }

    /// 当前工作区是否与检查点 `T` 一致。
    pub fn verify(&self, tree: &str) -> Result<bool> {
        Ok(self.snapshot()? == tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "harness-cp-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn snapshot_restore_roundtrip() {
        let root = tmp("roundtrip");
        let ws = root.join("ws");
        let dir = root.join("sessions");
        let cp = Checkpointer::new(&ws, &dir).unwrap();
        std::fs::write(ws.join("a.txt"), "hello\n").unwrap();
        let t = cp.snapshot().unwrap();
        assert_eq!(t.len(), 40);
        assert!(cp.verify(&t).unwrap());

        std::fs::write(ws.join("b.txt"), "extra\n").unwrap();
        assert!(!cp.verify(&t).unwrap(), "新增文件后应与检查点不同");

        cp.restore(&t).unwrap();
        assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "hello\n");
        assert!(!ws.join("b.txt").exists(), "还原必须删掉检查点之后新增的文件");
        assert!(cp.verify(&t).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unchanged_workspace_has_same_tree() {
        let root = tmp("unchanged");
        let cp = Checkpointer::new(&root.join("ws"), &root.join("sessions")).unwrap();
        let t1 = cp.snapshot().unwrap();
        let t2 = cp.snapshot().unwrap();
        assert_eq!(t1, t2, "文件没变时 T 不变，什么都不用传（文档 02）");
        let _ = std::fs::remove_dir_all(&root);
    }
}
