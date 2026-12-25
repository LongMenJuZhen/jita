import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import "./App.css";

type Profile = {
  node: { name: string };
  coordinator: { url: string; token: string };
};

type NodeInfo = {
  name: string;
  last_seen_ms: number;
  online: boolean;
};

type PoolNodesReply = {
  ok: boolean;
  now_ms: number;
  heartbeat_ms: number;
  offline_after_ms: number;
  nodes: NodeInfo[];
  online: string[];
};

type HeartbeatReply = {
  ok: boolean;
  now_ms: number;
  node: string;
  last_seen_ms: number;
  online: boolean;
};

const emptyProfile: Profile = {
  node: { name: "" },
  coordinator: { url: "", token: "" },
};

function errorText(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  return String(err);
}

function App() {
  const [profile, setProfile] = useState<Profile>(emptyProfile);
  const [path, setPath] = useState("");
  const [nodes, setNodes] = useState<NodeInfo[]>([]);
  const [status, setStatus] = useState("填写 coordinator URL 和节点名，然后保存或直接测试连接");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void (async () => {
      try {
        const [loaded, configPath] = await Promise.all([
          invoke<Profile>("load_profile"),
          invoke<string>("profile_path"),
        ]);
        setProfile({
          node: { name: loaded.node?.name ?? "" },
          coordinator: {
            url: loaded.coordinator?.url ?? "",
            token: loaded.coordinator?.token ?? "",
          },
        });
        setPath(configPath);
      } catch (err) {
        setStatus(errorText(err));
      }
    })();
  }, []);

  const { url, token } = profile.coordinator;
  const nodeName = profile.node.name;

  useEffect(() => {
    if (!url || !nodeName) return;
    const timer = window.setInterval(() => {
      void invoke("node_heartbeat", { profile }).catch(() => {});
    }, 5000);
    return () => window.clearInterval(timer);
  }, [url, token, nodeName]);

  async function run(action: () => Promise<string>) {
    setBusy(true);
    setStatus("请求中…");
    try {
      setStatus(await action());
    } catch (err) {
      setStatus(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  function saveProfile() {
    return run(async () => {
      const savedPath = await invoke<string>("save_profile", { profile });
      return `已保存到 ${savedPath}`;
    });
  }

  function checkHealth() {
    return run(async () => {
      const reply = await invoke<{ ok: boolean; service: string; now_ms: number }>(
        "coordinator_health",
        { profile },
      );
      return `连接正常：${reply.service}`;
    });
  }

  function sendHeartbeat() {
    return run(async () => {
      const reply = await invoke<HeartbeatReply>("node_heartbeat", { profile });
      const list = await invoke<PoolNodesReply>("pool_nodes", { profile });
      setNodes(list.nodes);
      return `心跳已发送：${reply.node}（${new Date(reply.last_seen_ms).toLocaleTimeString()}）`;
    });
  }

  function refreshNodes() {
    return run(async () => {
      const reply = await invoke<PoolNodesReply>("pool_nodes", { profile });
      setNodes(reply.nodes);
      return reply.nodes.length === 0
        ? "暂无节点"
        : `共 ${reply.nodes.length} 个节点，${reply.online.length} 个在线`;
    });
  }

  return (
    <main className="container">
      <h1>Jita</h1>

      <section className="card">
        <h2>Cloudflare 连接</h2>
        <label>
          Coordinator URL
          <input
            value={profile.coordinator.url}
            placeholder="https://jita-coordinator.<账号>.workers.dev"
            onChange={(e) => {
              const value = e.currentTarget.value;
              setProfile((p) => ({
                ...p,
                coordinator: { ...p.coordinator, url: value },
              }));
            }}
          />
        </label>
        <label>
          节点名
          <input
            value={profile.node.name}
            placeholder="my-pc"
            onChange={(e) => {
              const value = e.currentTarget.value;
              setProfile((p) => ({
                ...p,
                node: { ...p.node, name: value },
              }));
            }}
          />
        </label>
        <label>
          Token（可选）
          <input
            type="password"
            value={profile.coordinator.token}
            placeholder="Worker 配置了 AUTH_TOKEN 才需要填"
            onChange={(e) => {
              const value = e.currentTarget.value;
              setProfile((p) => ({
                ...p,
                coordinator: { ...p.coordinator, token: value },
              }));
            }}
          />
        </label>
        <p className="hint">
          配置文件：{path || "加载中…"}；窗口打开时每 5 秒自动发送心跳
        </p>

        <div className="actions">
          <button disabled={busy} onClick={saveProfile}>
            保存
          </button>
          <button disabled={busy} onClick={checkHealth}>
            测试连接
          </button>
          <button disabled={busy} onClick={sendHeartbeat}>
            发送心跳
          </button>
          <button disabled={busy} onClick={refreshNodes}>
            刷新节点
          </button>
        </div>
        <p className="status">{status}</p>
      </section>

      <section className="card">
        <h2>节点在线状态</h2>
        {nodes.length === 0 ? (
          <p className="muted">还没有节点数据，点「刷新节点」</p>
        ) : (
          <table>
            <thead>
              <tr>
                <th>节点</th>
                <th>状态</th>
                <th>最后心跳</th>
              </tr>
            </thead>
            <tbody>
              {nodes.map((node) => (
                <tr key={node.name}>
                  <td>{node.name}</td>
                  <td>
                    <span className={node.online ? "badge online" : "badge offline"}>
                      {node.online ? "在线" : "离线"}
                    </span>
                  </td>
                  <td>{new Date(node.last_seen_ms).toLocaleString()}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </main>
  );
}

export default App;
