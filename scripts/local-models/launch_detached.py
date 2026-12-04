#!/usr/bin/env python3
"""脱离启动 dsv4pro 服务 / 守护进程。

本机 agent 环境的 bash `&` / setsid nohup 脱离不可靠，统一用
`subprocess.Popen(start_new_session=True)` 让进程进入新会话，彻底脱离当前终端，
脱离后本脚本立即退出，被启动的进程随新会话独立存活。

用法:
  launch_detached.py --server          # 只启动 llama-server（脱离）
  launch_detached.py --supervisor      # 启动守护进程（脱离；守护会拉起服务并在退出后自动重启）
  launch_detached.py --supervisor --port 8126
  launch_detached.py --server --port 8126 --start-script /path/to/start.sh

日志: --server 写 /tmp/dsv4pro-server.log，--supervisor 写 /tmp/dsv4pro-supervisor.log。
"""
import argparse
import os
import subprocess

DEFAULT_START = "/home/jin/models/DeepSeek-V4-Pro-Qwen3.5-4B-UNCENSORED-heretic/start_dsv4pro.sh"
SUPERVISOR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "supervise_dsv4pro.sh")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    group = ap.add_mutually_exclusive_group(required=True)
    group.add_argument("--server", action="store_true", help="只启动 llama-server")
    group.add_argument("--supervisor", action="store_true", help="启动守护进程（自动重启服务）")
    ap.add_argument("--port", default="8126", help="服务端口（默认 8126）")
    ap.add_argument("--start-script", default=DEFAULT_START, help="llama-server 启动脚本")
    args = ap.parse_args()

    if args.supervisor:
        cmd = ["bash", SUPERVISOR, args.port, args.start_script]
        log_path = "/tmp/dsv4pro-supervisor.log"
    else:
        cmd = ["bash", args.start_script, args.port]
        log_path = "/tmp/dsv4pro-server.log"

    if not os.path.isfile(args.start_script):
        print(f"[ERROR] 启动脚本不存在: {args.start_script}", file=sys.stderr)
        raise SystemExit(1)

    with open(log_path, "a") as log:
        proc = subprocess.Popen(
            cmd,
            stdout=log,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,
            start_new_session=True,
        )
    mode = "supervisor" if args.supervisor else "server"
    print(f"launched pid={proc.pid} mode={mode} log={log_path}")


if __name__ == "__main__":
    import sys
    main()
