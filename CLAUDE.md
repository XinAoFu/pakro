# Pakro 项目 Claude Code 规则

本项目所有规则统一以根目录 [AGENTS.md](AGENTS.md) 为准，Claude Code CLI 每次会话必须完整遵守：

1. 停用 `dev-flow` skill，不加载或调用该 skill。
2. 开工前阅读 [AGENTS.md](AGENTS.md)、[docs/Pakro主架构文件与Agent规则.md](docs/Pakro主架构文件与Agent规则.md)、[docs/PLAN.md](docs/PLAN.md) 以及唯一的跨 Agent 对话记忆文件 [Agent/MEMORY.md](Agent/MEMORY.md)；用户当次最新指令优先。
3. **跨 Agent 对话记忆强制合并写入（唯一文件 `Agent/MEMORY.md`）**：
   - 无论使用哪个客户端或模型，每次与用户完成实质性对话后，都必须按时间顺序总结并合并写入项目根目录的**唯一文件** [Agent/MEMORY.md](Agent/MEMORY.md)（不得在 `Agent/` 下拆建多文件或子目录）：
     - 在「全部会话总索引」表尾追加或更新当前会话行；
     - 在「按时间顺序的逐会话详细总结」末尾追加或更新当前会话摘要（遵循文件末尾模板）；
     - 如有新的长期偏好、关键拍板或阻塞点，同步更新顶部「长期共识与当前状态速览」。
   - **必须明确写明**：客户端名称（`Claude Code CLI`）、**具体模型名称**（如 `claude-opus-5-5` / `claude-sonnet-5-5`，中途切换模型须写明对应时间点与切换前后模型）以及**带时区的精确时间**（`YYYY-MM-DD HH:MM ±HH:MM`）。
4. 未获用户当次明确授权，不得执行 Git 提交或推送；不替用户修改项目配置，不私自增加推测性防御代码。
