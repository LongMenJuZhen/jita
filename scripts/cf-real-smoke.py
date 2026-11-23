"""真实 Cloudflare 端到端冒烟（不进仓库，夜间验收用）。

部署一个 jita-test-* Worker → 鉴权漏洞回归 → 两节点签名续约 → 停止续约等 alarm 替补
→ 旧 driver 被拒 → 吊销 → 销毁并确认无残留。Token 只从环境变量读，不打印。
用法：python3 -I cf_real_smoke.py <jita 二进制> <worker 包目录> <账号 ID>
"""

import json
import os
import pathlib
import secrets
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


def main() -> int:
    jita, bundle, account = sys.argv[1], sys.argv[2], sys.argv[3]
    token = os.environ["JITA_CF_API_TOKEN"]
    cfg = pathlib.Path(tempfile.mkdtemp(prefix="jita-cf-real-"))
    name = "jita-test-" + secrets.token_hex(4)
    env = dict(os.environ, JITA_CONFIG_DIR=str(cfg))
    results: list[tuple[str, bool, str]] = []

    def check(label: str, ok: bool, detail: str = "") -> None:
        results.append((label, ok, detail))
        print(("PASS " if ok else "FAIL ") + label + (f"  ({detail})" if detail else ""), flush=True)

    def http(method: str, url: str, body=None, auth: str | None = None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(url, data=data, method=method)
        req.add_header("content-type", "application/json")
        # Cloudflare 会以 1010 拦截 Python-urllib 默认 UA；按 OpenCode/CF 惯例用自己的标识
        req.add_header("user-agent", "jita-smoke/0.1")
        if auth:
            req.add_header("x-jita-auth", auth)
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                text = r.read().decode()
                return r.status, (json.loads(text) if text.strip().startswith("{") else text)
        except urllib.error.HTTPError as e:
            return e.code, e.read().decode()[:200]

    def signer(sk: Ed25519PrivateKey, node: str):
        counter = [0]

        def sign(method: str, path: str, nonce: str | None = None) -> str:
            counter[0] += 1
            ts = int(time.time() * 1000)
            n = nonce or f"{node}-{ts}-{counter[0]}"
            payload = f"jita-coordinator-v1\n{method}\n{path}\n{ts}\n{n}".encode()
            return json.dumps({"node": node, "ts": ts, "nonce": n, "sig": sk.sign(payload).hex()})

        return sign

    def pub_hex(sk: Ed25519PrivateKey) -> str:
        from cryptography.hazmat.primitives import serialization

        return sk.public_key().public_bytes(
            serialization.Encoding.Raw, serialization.PublicFormat.Raw
        ).hex()

    deployed = False
    try:
        out = subprocess.run(
            [jita, "cloud", "deploy", "--account-id", account, "--worker-name", name,
             "--bundle", bundle, "--node-name", "node-a"],
            env=env, capture_output=True, text=True, timeout=300,
        )
        line = (out.stdout.strip().splitlines() or [""])[-1]
        dep = json.loads(line) if line.startswith("{") else {}
        deployed = True
        check("部署 + 首节点登记", dep.get("ok") is True, out.stderr.strip()[-200:] if not dep else name)
        if not dep.get("ok"):
            return 1
        base = dep["url"]
        raw = bytes.fromhex((cfg / "node.key").read_text().strip())
        sk_a = Ed25519PrivateKey.from_private_bytes(raw[:32])
        sk_b = Ed25519PrivateKey.generate()
        sa, sb = signer(sk_a, "node-a"), signer(sk_b, "node-b")

        # 新 workers.dev 子域在各边缘节点生效有先后，要连续多次 200 才算稳定
        streak, t0 = 0, time.time()
        while streak < 6 and time.time() - t0 < 180:
            code, v = http("GET", base + "/health")
            streak = streak + 1 if code == 200 else 0
            time.sleep(1 if code == 200 else 3)
        check("health（子域生效）", streak >= 6, f"{time.time() - t0:.0f}s")

        # 鉴权漏洞回归
        code, _ = http("POST", base + "/pool/approve", {"code": "000000"})
        check("未签名 approve 被拒", code == 401, str(code))
        code, _ = http("POST", base + "/pool/revoke", {"node": "node-a"})
        check("未签名 revoke 被拒", code == 401, str(code))
        code, _ = http("GET", base + "/pool/nodes")
        check("未签名读名册被拒", code == 401, str(code))
        code, _ = http("GET", base + "/pool/verify-auth/node-a/x/1")
        check("verify-auth 外部不可达", code == 404, str(code))

        # 第二个节点入池：join（公开）→ A 签名批准
        code, v = http("POST", base + "/pool/join", {"node": "node-b", "public_key": pub_hex(sk_b)})
        pair = v.get("code") if isinstance(v, dict) else None
        check("node-b 申请入池", code == 200 and bool(pair), str(v)[:80])
        code, v = http("POST", base + "/pool/approve", {"code": pair}, sa("POST", "/pool/approve"))
        check("A 签名批准 B", code == 200 and isinstance(v, dict) and v.get("ok") is True, str(v)[:80])
        code, v = http("GET", base + "/pool/nodes", auth=sa("GET", "/pool/nodes"))
        n = len(v.get("nodes", [])) if isinstance(v, dict) else -1
        check("签名读名册：2 个节点", n == 2, str(n))

        # 续约与副本上报
        sid = "real-" + secrets.token_hex(3)
        rp, st = f"/s/{sid}/renew", f"/s/{sid}"
        code, v = http("POST", base + rp, {"node": "node-a", "epoch": 0}, sa("POST", rp))
        epoch0 = v.get("epoch") if isinstance(v, dict) else None
        check("A 首次续约（接管 bootstrap）", code == 200 and isinstance(v, dict) and v.get("ok") is True, str(v)[:80])
        code, v = http("POST", base + f"/s/{sid}/report", {"node": "node-b", "seq": 5}, sb("POST", f"/s/{sid}/report"))
        check("B 上报副本 seq", code == 200, str(v)[:80])
        code, v = http("POST", base + rp, {"node": "node-a", "epoch": epoch0}, sa("POST", rp))
        check("A 再次续约", code == 200 and isinstance(v, dict) and v.get("ok") is True, str(v)[:80])

        replay = sa("POST", rp, nonce="fixed-nonce-1")
        http("POST", base + rp, {"node": "node-a", "epoch": epoch0}, replay)
        code, _ = http("POST", base + rp, {"node": "node-a", "epoch": epoch0}, replay)
        check("nonce 重放被拒", code == 401, str(code))
        code, _ = http("POST", base + rp, {"node": "node-a", "epoch": epoch0})
        check("未签名续约被拒", code == 401, str(code))
        forged = json.loads(sb("POST", rp))
        forged["node"] = "node-a"
        code, _ = http("POST", base + rp, {"node": "node-a", "epoch": epoch0}, json.dumps(forged))
        check("B 冒充 A 签名被拒", code == 401, str(code))
        code, v = http("GET", base + st, auth=sa("GET", st))
        check("状态：holder=A", code == 200 and isinstance(v, dict) and v.get("holder") == "node-a", str(v)[:120])

        # 停止续约，等 DO alarm 替补（TTL 20s + 宽限 5s）
        t0 = time.time()
        took = None
        while time.time() - t0 < 120:
            time.sleep(3)
            code, v = http("GET", base + st, auth=sb("GET", st))
            if isinstance(v, dict) and v.get("holder") == "node-b":
                took = time.time() - t0
                break
        new_epoch = v.get("epoch") if isinstance(v, dict) else None
        check("租约过期后由 alarm 替补给 B", took is not None, f"{took:.1f}s" if took else str(v)[:120])
        check("替补后 epoch +1", new_epoch == (epoch0 or 0) + 1, f"{epoch0} → {new_epoch}")
        code, v = http("POST", base + rp, {"node": "node-a", "epoch": epoch0}, sa("POST", rp))
        check("旧 driver A 用旧 epoch 续约被拒", isinstance(v, dict) and v.get("ok") is False, str(v)[:100])
        code, v = http("POST", base + rp, {"node": "node-b", "epoch": new_epoch}, sb("POST", rp))
        check("新 driver B 续约", isinstance(v, dict) and v.get("ok") is True, str(v)[:100])

        # 回合结束释放租约：空闲会话不被 alarm 来回替补；另一节点开始回合时直接接手
        rl = f"/s/{sid}/release"
        code, v = http("POST", base + rl, {"node": "node-a", "epoch": new_epoch}, sa("POST", rl))
        check("非持有人释放被拒", isinstance(v, dict) and v.get("ok") is False, str(v)[:100])
        code, v = http("POST", base + rl, {"node": "node-b", "epoch": new_epoch}, sb("POST", rl))
        check("B 回合结束释放租约", code == 200 and isinstance(v, dict) and v.get("ok") is True, str(v)[:100])
        time.sleep(35)  # 超过 TTL + 宽限：运行中的会话此时早该被替补
        code, v = http("GET", base + st, auth=sa("GET", st))
        check(
            "空闲会话过期后不被替补",
            isinstance(v, dict) and v.get("holder") == "node-b" and v.get("epoch") == new_epoch and v.get("active") is False,
            str(v)[:140],
        )
        code, v = http("POST", base + rp, {"node": "node-a", "epoch": new_epoch}, sa("POST", rp))
        claimed = v.get("epoch") if isinstance(v, dict) else None
        check("A 开始新回合接手空闲会话，epoch +1", isinstance(v, dict) and v.get("ok") is True and claimed == new_epoch + 1, str(v)[:100])
        code, v = http("POST", base + rp, {"node": "node-b", "epoch": new_epoch}, sb("POST", rp))
        check("接手后 B 旧 epoch 续约被拒", isinstance(v, dict) and v.get("ok") is False, str(v)[:100])
        code, v = http("POST", base + rl, {"node": "node-a", "epoch": claimed}, sa("POST", rl))
        check("A 释放", isinstance(v, dict) and v.get("ok") is True, str(v)[:100])

        # 吊销 B 之后 B 的签名请求被拒
        code, v = http("POST", base + "/pool/revoke", {"node": "node-b"}, sa("POST", "/pool/revoke"))
        check("A 签名吊销 B", code == 200 and isinstance(v, dict) and v.get("ok") is True, str(v)[:80])
        code, _ = http("GET", base + st, auth=sb("GET", st))
        check("被吊销的 B 请求被拒", code == 401, str(code))
    finally:
        if deployed:
            d = subprocess.run(
                [jita, "cloud", "destroy", "--yes", "--account-id", account, "--worker-name", name],
                env=env, capture_output=True, text=True, timeout=120,
            )
            check("销毁测试 Worker", '"ok":true' in d.stdout.replace(" ", ""), d.stdout.strip()[-120:])
            req = urllib.request.Request(
                f"https://api.cloudflare.com/client/v4/accounts/{account}/workers/scripts"
            )
            req.add_header("Authorization", "Bearer " + token)
            req.add_header("user-agent", "jita-smoke/0.1")
            with urllib.request.urlopen(req, timeout=30) as r:
                left = [s["id"] for s in json.load(r).get("result", []) if s["id"].startswith("jita-test-")]
            check("账号内无 jita-test-* 残留", not left, str(left))
    failed = [r for r in results if not r[1]]
    print(f"\n{len(results) - len(failed)}/{len(results)} 通过")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
