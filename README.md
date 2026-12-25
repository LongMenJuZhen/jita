# Jita

社区好，这是我的harness，我想对于用户，这个harness会有3个特别的好处

- 池化，你可以不太在意这个任务是在本地pc还是在服务器，随时都可以关上mac的屏幕
- ai友好，你可以让你的agent操作这个harness，替你盯盘。
- 开箱即用的内容创作工具，出于我个人的兴趣。

以上功能目前均未实现！！！
在此之前，我得先让他像一个普通的harness一样运行。

# 安装教程

需要 Rust 1.85+。

```bash
git clone https://github.com/LongMenJuZhen/jita.git
cd jita
cargo build -p jita --release
```

运行：

```bash
target/release/jita           # 打开窗口
target/release/jita daemon    # 无头节点
target/release/jita status    # 查看会话
```

在窗口的「凭据」页填写模型端点，或设置 `JITA_PROVIDER_BASE_URL`、`JITA_PROVIDER_API_KEY`、`JITA_PROVIDER_MODEL`。单机不需要 Cloudflare。

# 开发

```bash
cargo run                  # 打开窗口
cargo run -- daemon        # 无头节点
cargo test --workspace     # 跑测试
cargo build -p jita --no-default-features   # 无头构建
./scripts/verify-milestones.sh list         # 验收门槛
```

设计文档在 `docs/`，约束见 `CLAUDE.md` 和 `AGENTS.md`。
## 提示
这是一个rust项目，所以我们会在意性能，而且不会有python和ts项目那般的更新速度。
我们希望一切状态皆文件，一切功能皆服务。
另外这是一个半古法编程项目，虽然我们欢迎任何智能体贡献，但你的代码和消息要让人类易于理解。不要有远超人类的信息密度或者噪音。
# todo
- [ ] 先做出服务编排框架
  - [ ] 连接cloudflare
    - [ ] 机器的对象设计
  - [ ] 同步
    - [ ] 会话记录的数据模型
    - [ ] 配置同步
    - [ ] 多机接续
- [ ] gui框架
  - [ ] 看起来像一个普通的harness
    - [ ] 接入大模型
    - [ ] 对话ui
    - [ ] 生成式ui
- [ ] 核心对象
  - [ ] 探索
    - [ ] 看板
    - [ ] 定时任务
    - [ ] 连接
      - [ ] github
      - [ ] 社交平台
  - [ ] 项目-基于git
  - [ ] 空间-各式数据库
- [ ] 工具服务框架
  - [ ] python
  - [ ] 浏览器
  - [ ] ts
  - [ ] 3d-基于web，尽力就行。
- [ ] ai友好
  - [ ] CLI，GUI统一抽象
  - [ ] 接入前沿模型的sdk
  - [ ] 长期记忆
## 许可证

[GPL v3](LICENSE)
