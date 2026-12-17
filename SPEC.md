# yobirin-llm 仕様書

ローカルの推論エンジン（最初は llama.cpp の llama-server）を管理する、タスクトレイ常駐型の薄いラッパーアプリ。
pot（翻訳ソフト）からの OpenAI 互換リクエストを固定ポートで受け、必要に応じてモデルを読み込み、モデルごとのプロファイルに従ってリクエストを補正し、応答（SSE を含む）を中継する。

---

## 1. 目的と完成の条件

| # | 条件 | 確認方法 |
|---|---|---|
| 1 | pot からの翻訳が、Ollama（Hy-MT2 1.8B Q8）と同じかそれ以上の速さで返る | 同じ文章で Ollama と本アプリの応答時間をログから比較（ウォーム状態とコールド状態の両方） |
| 2 | 設定した待ち時間が過ぎると VRAM が解放され、次の依頼で自動的に読み込み直す | nvidia-smi でプロセスが消えることを確認 → pot から翻訳 → 結果が返る |
| 3 | 選んだ GPU だけが使われる | nvidia-smi で、llama-server が選んだ GPU にだけ載っていることを確認 |
| 4 | アプリを終了すると llama-server のプロセスが残らない | 「終了」とタスクマネージャーからの強制終了の両方で `Get-Process llama-server` が空になる |
| 5 | pot 側の設定手順が README に書かれている | README.md |

---

## 2. 全体の構成

```
pot ──HTTP──▶ [Proxy 127.0.0.1:8090] ──▶ [ModelManager] ──▶ [Engine: llama.cpp] ──▶ llama-server.exe (127.0.0.1:<空きポート>)
                     │                         ▲   │
                     │ Rewriter(Profile)       │   └─ 状態イベント ─▶ [Tray / Settings UI]
                     ▼                         │
                 Config (config.toml) ─────────┘
```

### 2.1 疎結合の方針（将来 vLLM などに差し替えるため）

- **エンジンは trait（Rust の共通インターフェース）の向こう側に置く。** ModelManager・Proxy・UI は llama.cpp を直接知らない。
  llama.cpp 固有のこと（起動引数、`--list-devices` の出力の読み取り、`/health` の意味、環境変数）は、すべて `LlamaCppEngine` の中に閉じ込める。
- **Proxy は ModelManager の trait（`Upstream`）だけに依存する。** 「上流の URL を借りる・返す」以外のことは知らない。
- **リクエストの補正（Rewriter）は純粋関数にする。** 入力は（受けた JSON、プロファイル、翻訳先の設定）、出力は（送る JSON）。I/O を持たず、単体テストできる。
- **UI はコマンドとイベントのチャネルだけでコアとやり取りする。** UI からコアのオブジェクトを直接操作しない。
- **Windows 固有の処理（ジョブオブジェクト、Mutex、自動起動、プロセス生成）は `platform` モジュールにまとめる。**

### 2.2 Cargo workspace 構成

| crate | 役割 | 依存してよいもの |
|---|---|---|
| `yobirin-core` | 設定の型と読み書き、プロファイル、Rewriter、言語判定、状態の型、各 trait の定義 | serde, toml（OS にも非同期ランタイムにも依存しない） |
| `yobirin-engine-llamacpp` | `Engine` trait の llama.cpp 実装 | core, tokio, platform |
| `yobirin-manager` | ModelManager（状態機械、アイドルタイマー、読み込みの一本化、異常終了時の再起動） | core, tokio |
| `yobirin-proxy` | hyper の HTTP サーバー、SSE の中継 | core, hyper, tokio |
| `yobirin-platform` | Windows API のラッパー（ジョブオブジェクト、プロセス生成、Mutex、自動起動） | windows crate |
| `yobirin-app`（bin） | トレイ（Win32 の Shell_NotifyIconW で直接作る）、メニュー、設定画面（egui）、ログ、配線 | すべて |

将来 vLLM を足すときは、`yobirin-engine-vllm` を追加して `Engine` を実装し、設定の `engine = "vllm"` で選ぶ。vLLM は Windows ではネイティブに動かず、WSL や Docker 経由になる見込み。そのため「プロセスの起動と停止」も `Engine` の責務にし、ModelManager はプロセスの実体を知らない形にする。

### 2.3 主要な trait

確定版は `crates/yobirin-core/src/engine.rs` と `upstream.rs`。以下の案からの変更点：
- `wait_ready` は中断用の引数を取らない（中断したいときは future を drop する。core を tokio に依存させないため）。
- `exited` は `wait_exit` に名前を変えた。
- `Upstream` に、推論中の異常終了を知らせる `report_failure(lease)` を足した。`active_profile` はやめて、`Lease` にモデルの定義（`Arc<ModelDef>`）を持たせた。

（以下は段階 1 の前に書いた案）

```rust
/// 推論エンジン（llama.cpp, vLLM, …）
trait Engine: Send + Sync {
    fn kind(&self) -> &'static str;                        // "llamacpp"
    async fn list_devices(&self) -> Result<Vec<Device>>;   // GPU の一覧
    async fn start(&self, spec: &LaunchSpec) -> Result<Box<dyn RunningInstance>>;
}

/// 起動中の 1 インスタンス
trait RunningInstance: Send + Sync {
    fn base_url(&self) -> &Url;                            // http://127.0.0.1:<port>
    async fn wait_ready(&self, cancel: CancellationToken) -> Result<()>;  // /health が 200 になるまで
    async fn exited(&self) -> ExitStatus;                  // 異常終了の検知
    async fn stop(self: Box<Self>, grace: Duration) -> Result<()>;
}

/// Proxy から見た上流
trait Upstream: Send + Sync {
    /// 必要なら読み込みを開始して完了まで待ち、推論の枠（同時に 1 つ）を確保して返す
    async fn acquire(&self) -> Result<Lease>;               // Lease を drop すると枠を返し、アイドルタイマーが始まる
    fn active_profile(&self) -> Arc<Profile>;
}

struct Device { id: String /* "CUDA0" など */, name: String, uuid: Option<String>, vram_mib: u64, backend: Backend }
struct LaunchSpec { model_path, ctx_size, device: Option<DeviceSelector>, extra_args: Vec<String>, env: Vec<(String,String)> }
```

---

## 3. 機能の仕様

### 3.1 プロキシ

- `127.0.0.1:<port>` だけで受ける。初期値は 8090 で、設定で変えられる。
- 受けるエンドポイントは次のとおり。
  - `POST /v1/chat/completions`：補正してから上流へ送る。`stream: true` なら SSE をバッファせずにそのまま中継する。
  - `GET /v1/models`：仮想モデル名 `yobirin`（設定で変更可）と、各モデルの ID を返す。
  - `GET /health`：プロキシ自身の生存確認（モデルの状態も JSON で返す）。
  - 上記以外の `/v1/*`：補正せずに素通しする（読み込みが必要なら同じように待つ）。
- リクエストの `model` フィールドは無視し、選択中のモデルを使う。将来は、`model` が既知の ID ならそのモデルを使う拡張を入れられるように、ID の解決は ModelManager 側に置く。
- 読み込み中に届いた依頼は、読み込みが終わるまでヘッダーも返さずに待つ。pot には時間切れがないので、待てば結果が返る。
- エラーの扱い
  - 読み込みに失敗したとき：`503`。本文は OpenAI 形式の `{"error":{"message":…,"type":"unavailable_error"}}`。
  - 推論中に llama-server が異常終了したとき：`502`。ストリーミング中ならそこで接続を閉じる。
  - 自動の再起動を止めている（赤の）状態のとき：`503`。

### 3.2 リクエストの補正（Rewriter とプロファイル）

**手順**
1. 受けた `messages` から**本文**と**pot の翻訳先**を取り出す。
   - 推奨形式：pot のプロンプトを `system: "$to"`、`user: "$text"` に設定してもらう。system が既知の言語名（`Japanese` など）だけのときは、それを pot の翻訳先とし、最後の user を本文とする。
   - pot の初期プロンプト：最後の user が `Translate into X:\n"""\n…\n"""` の形なら、X を翻訳先とし、`"""` の間を本文とする。
   - どちらでもないとき：最後の user の内容全体を本文とし、pot の翻訳先は「不明」とする。
2. 翻訳先を決める（3.3 節）。
3. プロファイルに従って `messages` を組み立て直し、パラメータを上書きする。
4. `stream`、`max_tokens` など、プロファイルが触らないキーは受けたものを残す。プロファイルの `drop_params` に書かれたキー（例：`top_p`、`frequency_penalty`、`presence_penalty`）は消す。

**プロファイル（config.toml に書く）**

```toml
[[models]]
id = "plamo-3-translate-2b"
name = "PLaMo 3 Translate 2B"
engine = "llamacpp"
path = 'C:\models\plamo-3-translate-2b-Q4_K_M.gguf'
ctx_size = 4096
extra_args = ["--jinja", "--no-prefill-assistant"]

[models.profile]
system = ""                                 # 空なら system を付けない
user_template = "{text}"                    # 使える変数: {text} {target_code} {target_name}
native_auto = true                          # 翻訳先が auto のとき、target_lang = "auto" をそのまま渡せる
drop_params = ["top_p", "frequency_penalty", "presence_penalty"]
[models.profile.params]
temperature = 0
stop = ["<|plamo:tag|>", "<|plamo:bos|>"]
[models.profile.chat_template_kwargs]
target_lang = "{target_code}"               # auto のときは "auto"

[[models]]
id = "hy-mt2-1.8b"
name = "Hy-MT2 1.8B"
engine = "llamacpp"
path = 'C:\models\hy-mt2-1.8b-q8_0.gguf'
ctx_size = 4096
extra_args = ["--jinja"]

[models.profile]
system = ""
user_template = "Translate the following segment into {target_name}, without additional explanation.\n\n{text}"
native_auto = false                         # auto のときはプロキシが文字の種類で決める
drop_params = ["frequency_penalty", "presence_penalty"]
[models.profile.params]                     # Ollama の設定と同じ値（段階 0 で確認済み）
temperature = 0.7
top_p = 0.6
top_k = 20
repeat_penalty = 1.05
```

### 3.3 翻訳先

- 設定値：`pot`（potに従う）、`auto`、`ja`、`en`。初期値は `auto`。設定画面で選ぶ。
- 決め方
  - `ja` / `en`：その言語。
  - `pot`：pot の翻訳先を言語コードに変換したもの。pot の翻訳先が不明なら `auto` として扱う。
  - `auto`：プロファイルが `native_auto = true` なら `auto` のまま渡す。`false` なら、本文にかな・カタカナ・漢字が含まれていれば `en`、含まれていなければ `ja` にする。
- pot の言語名と言語コードの対応表は core に持つ（`Japanese`→`ja`、`English`→`en`、`Simplified Chinese`→`zh-hans`、`Traditional Chinese`→`zh-hant`、`Korean`→`ko`、… ）。対応表にない言語名は `auto` として扱い、ログに警告を出す。
- `{target_name}` には、英語の言語名（`Japanese` など）を入れる。

### 3.4 モデルのライフサイクル（ModelManager）

状態：`Unloaded`（未ロード）→ `Loading`（ロード中）→ `Ready`（待機中）⇄ `Busy`（推論中）、`Sleeping`（スリープ中）、および `Failed`（異常）。

- **読み込み**：`Unloaded` のときに依頼が来たら、エンジンでインスタンスを起動し、`wait_ready` で準備完了を待つ。読み込み中に届いた依頼は、同じ 1 回の読み込みの完了を待つ（読み込みは 1 回だけ）。
- **同時実行**：llama-server は `-np 1` で起動する。推論の枠は 1 つで、2 つ目以降の依頼は届いた順に待たせる。
- **アンロード**：最後の Lease が返ってから `idle_timeout` が経過し、その間に依頼が来なければ、インスタンスを停止する（プロセスごと終了）。`idle_timeout = 0` なら下ろさない。推論中は下ろさない。`sleep_on_idle = true`（既定は `false`）のときは、プロセスを終了せずエンジン側のスリープ機能（`--sleep-idle-seconds`）でモデル本体のみ VRAM から解放して `Sleeping` に遷移し、次の依頼で高速に復帰する。
- **今すぐアンロード**：推論中なら、それが終わってから下ろす。待っている依頼があれば、それも処理してから下ろす。`Sleeping` 中に押した場合もプロセスごと終了して `Unloaded` にする。
- **モデルや GPU の変更**：処理中の依頼が終わってからインスタンスを停止し、`Unloaded` にする。新しい設定で読み込むのは次の依頼が来たとき。
- **異常終了**
  - 推論中なら、その依頼には 502 を返して `Unloaded` にする。次の依頼で起動し直す。
  - 起動から準備完了までの間に落ちた場合と、60 秒以内に 3 回落ちた場合は `Failed`（赤）にし、自動では起動し直さない。メニューの「再試行」か設定の変更で `Unloaded` に戻す。
- **停止の手順**：llama-server にはグレースフルに終了する手段がないため、`TerminateProcess` で止め、プロセスの終了を待つ（最長 5 秒）。

### 3.5 llama.cpp エンジン（LlamaCppEngine）

- **実行ファイル**：設定の `llama_server_path` を使う。空なら PATH から探す。PLaMo 3 には新しいビルドが必要（b8826 は非対応、b13083 で動作を確認）。標準は CUDA 12.4 版（[段階 0 の結果](docs/stage0-results.md)）。
- **GPU の一覧**：`llama-server --list-devices` の出力を読み取る。行の形式は ` <ID>: <名前> (<合計> MiB, <空き> MiB free)` で、ID の前半（`CUDA` か `Vulkan` か）からバックエンドを判断する。CUDA の場合は、`nvidia-smi --query-gpu=name,uuid,pci.bus_id --format=csv` があれば、それで UUID を補う。
- **GPU の選択の保存**：設定には GPU の**名前**を保存する（同じ名前の GPU が複数ある場合は、名前と何番目か）。起動のたびに一覧から ID を引き直す。保存した GPU が見つからなければ `Failed` にして通知する（勝手に別の GPU を使わない）。
- **起動引数**：`-m <path> --host 127.0.0.1 --port <空きポート> -c <ctx_size> -np 1 -ngl 999 --device <ID>` に加え、`--help` で対応を確認した高速化フラグ（`-fit off`、`-lm none`、`--no-warmup`、`--cache-ram 0`、`-ctxcp 0`、`--no-ui`、`--threads-http 2`、`-sm none`、`--no-mmproj-auto`、および `sleep_on_idle = true` 時の `--sleep-idle-seconds <秒>`）を、`extra_args` で上書きされていない範囲で付与する。
- **環境変数**
  - CUDA：`CUDA_DEVICE_ORDER=PCI_BUS_ID`、`CUDA_VISIBLE_DEVICES=<UUID>`、`GGML_VK_VISIBLE_DEVICES=-1`（CUDA から隠した GPU を Vulkan 経由で拾わないための保険。段階 0 で Ollama がそうなった）。CUDA_VISIBLE_DEVICES で 1 枚に絞ると、llama-server からは `CUDA0` しか見えなくなるため、`--device CUDA0` を指定する。
  - Vulkan：`GGML_VK_VISIBLE_DEVICES=<index>`。`--device` も同じように付け直す。
- **プロセスの生成**：`CREATE_NO_WINDOW` を付け、ジョブオブジェクト（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）に入れる。標準出力と標準エラーはパイプ経由でログファイル（`llama-server-YYYYMMDD.log`）に流しつつ、リッスン開始とスリープ遷移を検知する。
- **準備完了の判定**：ログのリッスン開始行を検知してから `GET /health` が 200 を返すことを確認する（ログが出ない場合の保険として短タイムアウトのポーリングも併用）。503 の間は待ち続ける。起動のタイムアウトは 120 秒（設定で変更可）。
- **空きポート**：`127.0.0.1:0` に一時的に bind して、OS が割り当てたポート番号を取る。起動に失敗したら、別のポートで 1 回だけやり直す。

### 3.6 トレイ

（段階 4 で変更：`tray-icon` + `muda` ではなく Win32 の `Shell_NotifyIconW` で直接作る。トレイ通知を出すため。また `yobirin-llm --exit` で、動いているインスタンスに終了を依頼できる）

- 起動時はトレイにだけ常駐し、タスクバーにもコンソールにも何も出さない（`#![windows_subsystem = "windows"]`）。
- **アイコン**：1 つの絵柄の右下に、状態を表す色の点を重ねる。灰＝未ロード、黄＝ロード中、緑＝待機中、紫＝スリープ中、青＝推論中、赤＝異常。ツールチップは状態表示の行と同じ文。
- **メニュー**

```
● 待機中 — PLaMo 3 Translate / RTX 4070 Ti        ← 押せない。翻訳先が auto 以外なら「/ →en」を付ける
───────────
GPU            ▸ ◉RTX 4070 Ti (12 GB)  ○RTX 3070 (8 GB)
アンロードまで  ▸ ○常駐 ○1分 ◉5分 ○15分 ○60分 (○カスタム N分)
今すぐアンロード                                    ← 未ロードのときは押せない
再試行                                              ← 異常のときだけ表示
───────────
Windows起動時に開始 ✓
ログを開く
設定…
終了
```

- **通知**：ポートが使えないとき、`Failed` になったとき、保存した GPU が見つからないときに、トレイ通知を出す。

### 3.7 設定画面（egui）

（段階 5 で確定：トレイとは別のプロセス `yobirin-llm --settings` として開き、config.toml だけでつながる。保存の直前にファイルを読み直して、画面で変えた項目だけを反映する。egui 0.35 + wgpu。詳しくは [段階 5 の結果](docs/stage5-results.md)）

- 「設定…」を押したときだけウィンドウを作り、閉じたら破棄する。
- 項目
  - 使うモデル（`[[models]]` の一覧から選ぶ）、GGUF のパス（ファイル選択ダイアログ）、コンテキスト長
  - 翻訳先（potに従う／auto／ja／en）
  - GPU、アンロードまでの時間（分。0 は常駐）
  - llama-server.exe のパス、プロキシのポート、起動のタイムアウト
  - Windows 起動時に開始
  - 「config.toml を開く」ボタン
- 「保存」で config.toml に書き、必要な部分だけを反映する（3.8 節）。

### 3.8 設定の保存と反映

- 保存先：`%APPDATA%\yobirin-llm\config.toml`。初回起動時に、初期値（PLaMo と Hy-MT2 のプロファイルを含む）で作る。
- config.toml は手で編集してもよい。ファイルの変更を監視し、保存されたら読み込み直す。読み取りに失敗したら通知し、それまでの設定を使い続ける。
- 変更の反映

| 項目 | 反映のしかた |
|---|---|
| 翻訳先、プロファイルの `system` / `user_template` / `params` / `chat_template_kwargs` / `drop_params` | 次の依頼から反映（再起動しない） |
| アンロードまでの時間 | タイマーを設定し直す |
| 自動起動 | レジストリを書き換える |
| モデル、GGUF のパス、GPU、コンテキスト長、`extra_args`、llama-server.exe のパス | 処理中の依頼が終わってから停止し、次の依頼で新しい設定で読み込む |
| プロキシのポート | プロキシだけを起動し直す |

### 3.9 異常時の扱い

| 状況 | 動作 |
|---|---|
| アプリの二重起動 | 名前付き Mutex `Local\yobirin-llm` で判定し、2 つ目は何もせずに終了する |
| ポートが既に使われている | 通知し、アイコンを赤にする。アプリは終了しない。設定でポートを変えれば起動し直す |
| llama-server の異常終了 | 3.4 節のとおり |
| 読み込み中に依頼が重なる | 1 回の読み込みを一緒に待つ（3.4 節） |
| アプリが落ちる | ジョブオブジェクトにより、llama-server も OS が終了させる |
| 「終了」を選ぶ | 新しい依頼の受付を止める → インスタンスを停止してプロセスの終了を確認する → トレイのアイコンを消して終了する |

### 3.10 ログ

- 保存先：`%LOCALAPPDATA%\yobirin-llm\logs\`。アプリのログ（`app-YYYYMMDD.log`）と llama-server の出力（`llama-server-YYYYMMDD.log`）を分ける。7 日より古いファイルは起動時に消す。
- 依頼ごとに 1 行：時刻、モデル、翻訳先（決めた値と、その根拠）、stream の有無、読み込み待ちの時間、最初のトークンまでの時間、全体の時間、結果のステータス。
- 翻訳する本文と結果は、初期設定では記録しない（設定の `log_bodies = true` で記録する）。
- 「ログを開く」を押すと、エクスプローラーでフォルダを開く。

### 3.11 自動起動

`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` に `yobirin-llm = "<exe のパス>"` を書く（オフのときは消す）。

---

## 4. config.toml（全体の例）

```toml
port = 8090
model_alias = "yobirin"
active_model = "plamo-3-translate-2b"
target = "auto"                 # pot | auto | ja | en
idle_timeout_sec = 300          # 0 = 常駐
gpu = { name = "NVIDIA GeForce RTX 4070 Ti", index = 0 }
llama_server_path = ""          # 空なら PATH から探す
load_timeout_sec = 120
log_bodies = false

[[models]]
# … 3.2 節のとおり
```

---

## 5. 対象外（今回は作らない）

- モデルのダウンロード機能（README に手順を書く）
- プロファイルを編集する画面（config.toml を直接書き換える）
- 複数モデルの同時常駐、複数 GPU へのモデルの分割
- LAN への公開、API キーによる認証
- vLLM などのエンジンの実装（差し替えられる構造だけを用意する）
