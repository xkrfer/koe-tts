# koe-tts

自托管语音合成服务，与 [koe-asr](https://github.com/xkrfer/koe-asr) 配套。Rust、Axum、Tokio 通过官方 C API 调用 [NeuTTS Mini 1](https://huggingface.co/neuphonic/neutts-mini-1)。CPU 推理，支持 OpenAI Audio Speech 常用参数、分段流式 PCM、WAV 和 MP3。服务器无需 Python、GPU 或容器。

默认监听 `127.0.0.1:8001`，预加载中、英、日、韩共 9 个音色。模型和字典需由使用者自行授权下载。参见 [实测记录](TESTING.md)。

## API Key 与模型授权

| 凭据 | 使用位置 | 作用 |
|---|---|---|
| `TTS_API_KEY` | 服务和客户端 | `Authorization: Bearer …`。安装脚本首次生成 32 字节随机数并转为十六进制。升级保留原值。 |
| `HF_TOKEN` | 仅下载机执行 `fetch` 时 | Hugging Face 只读令牌。先在[模型页](https://huggingface.co/neuphonic/neutts-mini-1)接受许可，再用同一账号创建。Fine-grained 令牌要允许读取已获授权的公共 gated 仓库。 |

不要把这两个密钥写进源码、命令历史或镜像。常驻服务无需 Hugging Face 令牌。`TTS_API_KEY` 和 `koe-asr` 的密钥可独立轮换。

## 从源码运行

构建机需要稳定版 Rust（实测 1.101）、系统链接器、Python 3.10+、curl 和 CA 证书。MP3 需要带 `libmp3lame` 的 FFmpeg。Linux amd64 需要 AVX2，Linux arm64 需要 Armv8.2-A、DotProd 和 FP16；官方 Linux 运行库要求 glibc 2.28+。也可在 Apple Silicon 上开发。

```sh
cargo build --locked --release
# 选择当前平台：linux-amd64、linux-arm64 或 macos-arm64
python3 scripts/runtime.py linux-amd64
# 在已安全注入 HF_TOKEN 的环境执行。默认含日语字典。
./target/release/koe-tts fetch
unset HF_TOKEN
./target/release/koe-tts verify
```

前台运行时，在客户端与服务端通过密钥管理器配置同一个 `TTS_API_KEY`。可用 `openssl rand -hex 32` 生成。工作目录须由可信用户控制。

```sh
./target/release/koe-tts serve
```

`fetch` 固定[模型版本](https://huggingface.co/neuphonic/neutts-mini-1/tree/0d00c58515ae2063ef41a9781a64005a0bab6ed0)，校验上游 `SHA256SUMS` 的 Git 对象 ID，逐文件核对 SHA-256，验证成功后原子替换。基础权重约 79 MB，日语字典约 107 MB。不需要日语时，可在下载和运行时都配置 `SUPPORTED_LANGUAGES=zh,en,ko`。`verify` 和 `serve` 仅使用本地文件，缺失或校验失败会退出。

## Linux 发布包与离线部署

在对应架构的 Linux 构建机执行 `./scripts/release.sh amd64` 或 `./scripts/release.sh arm64`。交叉编译时另需对应 Rust target 和 GNU 兼容链接器。脚本校验官方 NeuTTS 2.0.1 wheel，提取动态库、发音数据、音色和授权材料，并打包服务、源代码、构建脚本与依赖声明。输出到 `dist/`，不含模型、密钥或 `.env`。

将匹配架构的压缩包、`SHA256SUMS` 和下载机生成的整个 `models/` 目录传到目标机的同一私有目录。Debian / Ubuntu 示例：

```sh
sudo apt-get install -y ffmpeg openssl
name=koe-tts-linux-$(dpkg --print-architecture)
grep " $name.tar.gz\$" SHA256SUMS | sha256sum -c -
tar -xzf "$name.tar.gz"
cp -R models "$name/"
cd "$name"
sudo ./deploy/install.sh
curl --retry 10 --retry-connrefused --retry-delay 1 -fsS http://127.0.0.1:8001/health
```

脚本创建 `koe-tts` 系统用户，安装 `/usr/local/bin/koe-tts`、`/usr/local/lib/koe-tts/` 和 `/var/lib/koe-tts/models/`。配置位于 `/etc/koe-tts/.env`，属主为 `root:koe-tts`，权限 `0640`。通过可信终端将其中的 `TTS_API_KEY` 保存到客户端的密钥管理器。修改配置或轮换密钥后执行 `sudo systemctl restart koe-tts`。排障可用 `sudo journalctl -u koe-tts -n 30`。

## 接口

`GET /health` 免鉴权，完成校验和预加载后才开始监听。其余接口需要 Bearer 鉴权。公网部署时请在反向代理终止 TLS，仅转发 `/v1/*`，关闭响应缓冲及敏感内容日志，限制客户端读写超时。服务不保存文本、生成音频或密钥日志；引擎遥测关闭。

```sh
curl -fsS http://127.0.0.1:8001/v1/models -H "Authorization: Bearer $TTS_API_KEY"
curl -fsS http://127.0.0.1:8001/v1/audio/voices -H "Authorization: Bearer $TTS_API_KEY"
curl -fsS http://127.0.0.1:8001/v1/audio/speech \
  -H "Authorization: Bearer $TTS_API_KEY" -H 'Content-Type: application/json' \
  -d '{"model":"neutts-mini-1","voice":"mei","input":"你好，欢迎使用语音合成服务。","response_format":"wav"}' \
  -o speech.wav
```

`POST /v1/audio/speech` 使用 JSON，最大请求体 512 KiB。未知字段返回 400。

| 字段 | 行为 |
|---|---|
| `model` | 必填，`neutts-mini-1`。 |
| `input` | 必填，含可发音文字或数字。默认最多 4096 个 Unicode 码点。 |
| `voice` | 默认 `mei`。中文 `mei`、`wei`、`hao`；英语 `amelia`、`oscar`；日语 `haruka`、`kenji`；韩语 `minji`、`junho`。 |
| `language` | 扩展参数。默认使用所选音色的语言，也可显式指定启用的语言。每个请求使用同一种语言。 |
| `response_format` | 默认 `mp3`（96 kbps），可选 `wav` 或 `pcm`。PCM 是无文件头、24 kHz、单声道、16 位有符号小端。 |
| `speed` / `stream_format` | 仅接受 `1.0` / `audio` 或省略。暂不支持变速、SSE、声音克隆及词级时间戳。 |

错误返回 `{"error":{"message":"…","type":"…","param":null,"code":400}}`。400 参数或文本无效，401 密钥无效，408 超时，413 输入超限，429 推理实例已满，500 合成或编码失败。遇到 429 请退避重试。

### Python OpenAI SDK

```python
import os
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:8001/v1", api_key=os.environ["TTS_API_KEY"])
with client.audio.speech.with_streaming_response.create(
    model="neutts-mini-1", input="今天阳光很好。我们去公园走一走吧！",
    voice="mei", response_format="pcm",
) as response:
    with open("speech.pcm", "wb") as f:
        for chunk in response.iter_bytes():
            f.write(chunk)
```

### 长文本和流式输出

NeuTTS 每次原生调用最多生成 30 秒。服务先按标点、空白与字素边界分段，首段预算较短。每段合成后检查 `neutts_audio_cut_short`。引擎拒绝过长输入或截断时，丢弃该段结果并拆小重试。确认完整的段只发送一次。句尾、分号和换行会增加短暂停顿。分句可能影响跨段语调，连续数字或无标点长文需按实际内容试听。

`pcm` 按完整段流式输出，首包需等待第一段通过检查。客户端可边收边播。已返回 HTTP 200 后若发生错误，连接会异常结束，客户端应将该响应视为不完整。`wav` 和 `mp3` 在完整合成后返回。一次请求最多生成 1200 秒音频，也受超时限制。断开连接或超时后，在下一个原生回调处协作取消。

## 配置

读取当前目录 `.env`，进程环境变量优先。完整范例见 [.env.example](.env.example)。

| 配置 | 默认值及说明 |
|---|---|
| `TTS_API_KEY` | 必填，16–256 位可见 ASCII，推荐 64 位随机十六进制字符串。 |
| `HOST` / `PORT` | `127.0.0.1` / `8001`。 |
| `SUPPORTED_LANGUAGES` / `DEFAULT_VOICE` | `zh,en,ja,ko` / `mei`。默认音色必须属于启用的语言。 |
| `TTS_THREADS` | `2`，每个模型的推理线程数。 |
| `TTS_MAX_CONCURRENCY` | `1`，每个并发槽常驻一个独立模型。增加时需考虑 CPU 和内存。 |
| `TTS_MAX_CHARS` | `4096`，可在 1–32768 范围内调整。 |
| `TTS_REQUEST_TIMEOUT_SECONDS` | `120`，包含请求体读取、生成和编码。调高时同步调整 systemd 的 `TimeoutStopSec` 和代理超时。 |
| `MODEL_DIR` / `RUNTIME_DIR` | `./models` / `./runtime`。安装脚本使用绝对路径。运行库目录必须可信。 |

## 上游许可

[NeuTTS 引擎和模型](https://github.com/neuphonic/neutts/blob/main/LICENSE)采用 NeuTTS Open License 1.1，商用有年营收门槛，商用前请核对第 5 条。内置音色来源及署名见 [VOICES.md](https://github.com/neuphonic/neutts/blob/main/neutts/voices/VOICES.md)。发布包保留 `runtime/licenses/`、`runtime/voices/VOICES.md` 和 `THIRD_PARTY.txt`。本仓库未为新增服务代码另行指定开源许可。
