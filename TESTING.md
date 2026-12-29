# 验证记录

使用 NeuTTS 2.0.1 官方运行库、校验过的 Mini 1 权重、日语字典、1 个实例和 2 个推理线程。测试脚本在本机临时端口启动服务，使用随机密钥，完成后终止进程。测试文本见 `scripts/verify.py`。

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
# 先按 README 准备 runtime/ 和 models/
python3 scripts/verify.py
# 已安装 openai 时可附加 SDK 测试
python3 scripts/verify.py --sdk
# 已通过 fetch --cloning 准备语音编码器时，测试合成样本录入和删除
python3 scripts/verify.py --sdk --cloning
```

## 0.3.0 中英混读

在 Linux amd64 上对同一句 `Good morning. Please check your email before the meeting starts at nine.` 做合成和英文回转写。省略音色时，0.2.0 使用中文 `mei`，该样本回转写为空；自动模式使用 `amelia`，回转写为 `Good morning, please check your email before the meeting starts at 9.`。单次回转写不能替代音质听评。

混读样本为 `请跟我读：Please check your email before the meeting starts at nine. 谢谢。`。英文识别器对整段混合音频返回空文本，因此改用逐段 PCM 比对。三个片段与独立的中文、英文、中文合成结果按顺序逐字节匹配。`scripts/verify.py` 还检查固定音色、显式语言、音色别名和纯英文的默认路由。

## 0.2.0 兼容性测试

在 macOS 和 Linux amd64 上分别验证 6 种格式 × 2 种传输方式。验证程序解码 SSE 的 Base64 分片、检查 `speech.audio.done`，并用 FFmpeg 解码每种封装格式。原始 PCM 直接检查字节数与时长。需要完整的 FFmpeg；`--skip-mp3` 跳过所有涉及 FFmpeg 的格式和变速验证。

| 语速 | 0.25× | 0.8× | 1× | 1.25× | 4× |
|---|---:|---:|---:|---:|---:|
| Linux amd64 同一句中文的时长（秒） | 10.356 | 3.230 | 2.600 | 2.081 | 0.649 |

通过官方 Python SDK 和 HTTPS 测试 `gpt-4o-mini-tts`、`alloy`、`speed=1.25`、中文复合风格指令和 PCM SSE。一次请求返回 286 个增量事件、40.438 秒音频，首次收到音频耗时 0.662 秒，完整接收耗时 5.328 秒。该结果包含网络和反向代理耗时。

在 macOS、Linux amd64 和 arm64 上用自生成的 WAV 验证：缺少有效授权确认返回 400、创建音色、读取元数据、用 `voice.id` 合成、删除后查询返回 404。测试使用独立的临时音色目录。未测试自然人录音的音色相似度。

## 0.1.0 真实推理样本

一次请求发送五段相同的中文短文，PCM 格式。首段延迟从发起 HTTP 请求计至客户端读到前 512 字节。RTF 为总耗时除以音频时长。以下为单次运行样本，不能代表生产环境吞吐量。

| 环境 | 首段延迟 | 总耗时 | 音频时长 | RTF |
|---|---:|---:|---:|---:|
| macOS Apple Silicon，debug | 0.338 s | 4.106 s | 51.39 s | 0.080 |
| Linux amd64，Apple Silicon 模拟，release | 2.042 s | 20.326 s | 50.59 s | 0.402 |
| Linux arm64，容器，release | 0.478 s | 4.928 s | 51.39 s | 0.096 |

- 三个环境均通过：预加载、无密钥和错误密钥返回 401、模型与音色查询、参数校验、超限 413、并发 429、中英日韩 WAV 和长文 PCM。Linux 两个容器均禁网，使用 `--skip-mp3`。
- macOS 额外验证 FFmpeg 编码 MP3 和 OpenAI Python SDK 3.76.1 的模型列表、WAV 和流式 PCM 调用。
- 单元测试以模拟拒绝/截断验证拆分重试不会重播已成功的片段，并覆盖字素边界、取消和无法继续拆分的输入。长文真实测试验证跨段输出，未强制触发原生截断。
- Linux amd64 临时容器重复执行安装脚本，验证服务用户可读模型、密钥随机生成和升级保留、`.env` 权限为 0640。容器中模拟了 `systemctl` 和 FFmpeg 命令，未验证真实 systemd 启停。
- 未做音质听评或长期负载测试。不同 CPU 的输出时长可能有少量差异。
