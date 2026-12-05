//! v0.8.2: Provider factory — single entry point to construct an
//! `Arc<dyn Provider>` for any of the 11 supported providers, plus
//! the FallbackProvider wrapper for multi-key rotation.
//!
//! Pure factory: takes a name + turns + fallbacks, returns a provider.
//! No side effects beyond reading env vars (which is the convention
//! for provider config).
//!
//! Extracted from `main.rs` so each provider branch can be unit-tested
//! and so adding a new provider is a 1-file change instead of editing
//! the god-function.

use std::sync::Arc;

use anyhow::{Context, Result};

use nini_ai::fixture::{FixtureTurn, ProgrammedProvider};
use nini_ai::provider_registry::{
    self, ProviderEntry, API_ANTHROPIC_MESSAGES, API_OPENAI_COMPLETIONS, API_OPENAI_RESPONSES,
};
use nini_core::config_value::resolve_config_value_detailed;
use nini_core::provider::{Provider, Usage};
use nini_core::settings::{ModelsJson, ProviderCompat, ProviderConfig, ThinkingLevelMap};

use nini_ai::openai::{MaxTokensField, OpenAiCompat};
use nini_ai::provider_overrides::ModelOverride;

/// A provider that the user's own `models.json` declares but does not
/// configure completely.
///
/// The type exists so a caller can tell "the file the user wrote is
/// incomplete" from "the backend could not be built": the first must not
/// be papered over with a fixture (the reason the user needs is the
/// reason they are missing), the second may be.
#[derive(Debug)]
pub(crate) struct ModelsJsonProviderError {
    /// The sentence the user reads. It names the provider the user
    /// wrote and the item that is missing. The three phrases Pi uses
    /// are reproduced verbatim, because a refusal that names a
    /// different missing item than Pi's is a refusal the user cannot
    /// act on.
    pub(crate) detail: String,
    /// Why the value could not be read, when it was there and could
    /// not be resolved.
    ///
    /// Pi does not show this to the user: it resolves a credential with
    /// `resolveConfigValueOrThrow`
    /// (`resolve-config-value.js:199-217`), the failure is swallowed by
    /// the authentication layer, and the user is told
    /// `No API key found for <provider>.` (`auth-guidance.js:17-19`).
    /// nini says the same thing and keeps the reason here, where a
    /// diagnostic can have it.
    pub(crate) cause: Option<nini_core::config_value::ConfigValueError>,
}

impl std::fmt::Display for ModelsJsonProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ModelsJsonProviderError {}

/// What nini knows about a provider it ships with.
///
/// Three columns, and the order of the columns is the order of the
/// fallback chain:
///
///   * `default_base` — the built-in's own default host, referenced by
///     the constant's **real** name (only `openai`, `anthropic` and
///     `openai_responses` call theirs `DEFAULT_BASE_URL`);
///   * `base_env` — the `*_BASE_URL` variable the built-in branch reads.
///     It is still the user's way of pointing nini at a gateway, and
///     v0.8.4 was a bugfix about exactly that;
///   * `api` — the api this provider speaks, and the credential
///     variables it may fall back to.
///
/// `openai-compat` is the one built-in with **no** default base URL: its
/// constructor takes the base URL, so there is nothing to fall back to.
struct Builtin {
    default_base: Option<&'static str>,
    base_env: Option<&'static str>,
    api: &'static str,
    key_envs: &'static [&'static str],
}

/// The providers nini ships with, and what each one defaults to.
const BUILTINS: &[(&str, Builtin)] = &[
    (
        "anthropic",
        Builtin {
            default_base: Some(nini_ai::anthropic::DEFAULT_BASE_URL),
            base_env: Some("ANTHROPIC_BASE_URL"),
            api: "anthropic-messages",
            key_envs: &["ANTHROPIC_API_KEY"],
        },
    ),
    (
        "openai",
        Builtin {
            default_base: Some(nini_ai::openai::DEFAULT_BASE_URL),
            base_env: Some("OPENAI_BASE_URL"),
            api: "openai-completions",
            key_envs: &["OPENAI_API_KEY"],
        },
    ),
    (
        "openai-responses",
        Builtin {
            default_base: Some(nini_ai::openai_responses::DEFAULT_BASE_URL),
            // The built-in branch reads no `*_BASE_URL` at all, so there
            // is no environment layer for this one.
            base_env: None,
            api: "openai-responses",
            key_envs: &["OPENAI_API_KEY"],
        },
    ),
    (
        "openai-compat",
        Builtin {
            default_base: None,
            base_env: Some("OPENAI_BASE_URL"),
            api: "openai-completions",
            key_envs: &["OPENAI_API_KEY"],
        },
    ),
    (
        "google",
        Builtin {
            default_base: Some(nini_ai::google::GEMINI_BASE_URL),
            base_env: Some("GOOGLE_BASE_URL"),
            // Pi's built-in API for this one is `google-generative-ai`.
            // nini has no such implementation: its `google` speaks the
            // OpenAI-compatible protocol (`GoogleProvider` wraps
            // `OpenAiCompatProvider`), so the API it can be built from
            // is `openai-completions`. Naming Pi's API here would make
            // every `google` entry in a user's `models.json` fail with
            // `No API provider registered for api: google-generative-ai`.
            api: "openai-completions",
            key_envs: &["GOOGLE_API_KEY", "GEMINI_API_KEY"],
        },
    ),
    (
        "deepseek",
        Builtin {
            default_base: Some(nini_ai::deepseek::DEEPSEEK_BASE_URL),
            base_env: Some("DEEPSEEK_BASE_URL"),
            api: "openai-completions",
            key_envs: &["DEEPSEEK_API_KEY"],
        },
    ),
    (
        "groq",
        Builtin {
            default_base: Some(nini_ai::groq::GROQ_BASE_URL),
            base_env: Some("GROQ_BASE_URL"),
            api: "openai-completions",
            key_envs: &["GROQ_API_KEY"],
        },
    ),
    (
        "mistral",
        Builtin {
            default_base: Some(nini_ai::mistral::MISTRAL_BASE_URL),
            base_env: Some("MISTRAL_BASE_URL"),
            api: "openai-completions",
            key_envs: &["MISTRAL_API_KEY"],
        },
    ),
    (
        "cohere",
        Builtin {
            default_base: Some(nini_ai::cohere::COHERE_BASE_URL),
            base_env: Some("COHERE_BASE_URL"),
            api: "openai-completions",
            key_envs: &["COHERE_API_KEY"],
        },
    ),
];

// ---------------------------------------------------------------------------
// R5：Pi 的 provider **薄壳**
// ---------------------------------------------------------------------------
//
// Pi 0.85.1 的 `builtinProviders()` 有 40 个 provider，但协议方言高度集中：
// 6 个 nini 已原生实现，5 个需要新协议或 OAuth（本轮不做），剩下 **28 个**
// 用的都是 nini **已经实现**的方言 —— 缺的只是「名字 → base URL + 密钥环境
// 变量」这条映射。权威表在 `nini_ai::provider_registry`（只读）。
//
// 所以「补齐 provider」的成本不在协议，在配置。

/// 薄壳的 base URL 覆盖变量名：`{ID}_BASE_URL`（`-` 换成 `_`，大写）。
///
/// 例：`together` → `TOGETHER_BASE_URL`，`cloudflare-ai-gateway` →
/// `CLOUDFLARE_AI_GATEWAY_BASE_URL`。
fn base_url_env_var(id: &str) -> String {
    format!("{}_BASE_URL", id.replace('-', "_").to_uppercase())
}

/// 解析一个薄壳的 base URL。
///
/// 顺序：
///
///   1. `{ID}_BASE_URL` 环境变量（用户指向网关 / 代理的既有约定）；
///   2. 表里的默认 base URL；
///   3. 都没有 → **显式拒绝**，说清楚缺什么、怎么给。
///
/// 第 3 步不是「fallback 到某个猜的 host」：Pi 那几个 provider 的 baseUrl 里
/// 带 `{CLOUDFLARE_ACCOUNT_ID}` 之类的占位符，静态表填不了，猜一个 URL 只会
/// 把请求发到错误的地方。
pub fn resolve_shell_base_url(entry: &ProviderEntry) -> Result<String> {
    let var = base_url_env_var(entry.id);
    if let Ok(base) = std::env::var(&var) {
        let base = base.trim();
        if !base.is_empty() {
            return Ok(base.to_string());
        }
    }
    if let Some(base) = entry.base_url {
        return Ok(base.to_string());
    }
    anyhow::bail!(
        "provider {id} needs a base URL: set {var}=<url>, or declare \"{id}\" in your models.json with a baseUrl",
        id = entry.id,
        var = var,
    )
}

/// 用薄壳的方言对应的实现构造 provider。
///
/// 三个方言的实现都是 nini 已经有的（`openai_compat` / `anthropic` /
/// `openai_responses`），所以这里没有新协议，只有接线。
///
/// OpenAI 兼容方言额外带上 [`nini_ai::openai_compat::detect_compat`] 推导出来
/// 的 wire 差异：OpenAI 兼容生态不统一，DeepSeek / Together / Zai / Moonshot
/// 收 `max_tokens`，其中一批还拒绝 `store` —— 照抄 OpenAI 的拼写会失败。
fn build_thin_shell(
    entry: &ProviderEntry,
    base_url: String,
    api_key_override: Option<&str>,
    fallback_keys: &[String],
    fallback_base_urls: &[String],
) -> Result<Arc<dyn Provider>> {
    let api_key = resolve_api_key(api_key_override, entry.api_key_env, entry.id)?;
    match entry.api {
        API_OPENAI_COMPLETIONS => Ok(with_fallback_keys(
            &api_key,
            Some(base_url.as_str()),
            fallback_keys,
            fallback_base_urls,
            |key, base| {
                let base = base.unwrap_or(base_url.as_str());
                let compat = nini_ai::openai_compat::detect_compat(entry.id, base);
                Arc::new(
                    nini_ai::openai_compat::OpenAiCompatProvider::new(base, key)
                        .with_compat(compat),
                )
            },
        )),
        API_ANTHROPIC_MESSAGES => Ok(with_fallback_keys(
            &api_key,
            Some(base_url.as_str()),
            fallback_keys,
            fallback_base_urls,
            |key, base| -> Arc<dyn Provider> {
                let base = base.unwrap_or(base_url.as_str());
                Arc::new(
                    nini_ai::anthropic::AnthropicProvider::new(key).with_base_url(base.to_string()),
                )
            },
        )),
        API_OPENAI_RESPONSES => Ok(with_fallback_keys(
            &api_key,
            Some(base_url.as_str()),
            fallback_keys,
            fallback_base_urls,
            |key, base| -> Arc<dyn Provider> {
                let base = base.unwrap_or(base_url.as_str());
                Arc::new(
                    nini_ai::openai_responses::OpenAiResponsesProvider::new(key)
                        .with_base_url(base.to_string()),
                )
            },
        )),
        other => anyhow::bail!("No API provider registered for api: {other}"),
    }
}

/// nini 认识的 provider 名字（原生实现 + 薄壳）。
fn known_provider_ids() -> Vec<&'static str> {
    provider_registry::all().map(|e| e.id).collect()
}

/// The provider configuration a `models.json` entry resolves to.
#[derive(Debug)]
struct ResolvedProvider {
    api: String,
    base_url: String,
    api_key: String,
    /// Provider-level request headers (`headers` in `models.json`).
    ///
    /// Pi: `ProviderConfigSchema.headers?` (`model-config.js:177`).
    /// Every request of this provider carries them.
    headers: Vec<(String, String)>,
    /// The header the API key travels in (`authHeader` in `models.json`).
    ///
    /// `None` = the provider's own default (`Authorization: Bearer` for the
    /// OpenAI dialects, `x-api-key` for Anthropic).
    auth_header: Option<&'static str>,
    /// Per-model overrides, keyed by the model id (`models[]` in
    /// `models.json`, plus the provider-level `modelOverrides`).
    ///
    /// Pi resolves the override by the model id
    /// (`rawModelHeaders`, `provider-composer.js:274-283`), so the key is
    /// `req.model` verbatim.
    model_overrides: std::collections::BTreeMap<String, ModelOverride>,
    /// 这个 provider 的 **model 级** compat。
    ///
    /// Pi 的 compat 是**按模型**的（`models[].compat` /
    /// `modelOverrides[id].compat`，`model-config.js:152` / `170`），而 nini 的
    /// 方言描述符是**按 provider** 的（`nini_ai::openai::OpenAiCompat`），
    /// 所以 nini 把这个 provider 各个模型声明的 model 级 compat 合成一个，
    /// 叠在 provider 级的 compat 之上——Pi 的顺序也是这样：model 级压
    /// provider 级（`mergeCompat(providerConfig.compat, definition.compat)`，
    /// `provider-composer.js:75`）。
    model_compat: Option<ProviderCompat>,
}

/// Look up what nini knows about a provider it ships with.
fn builtin_of(id: &str) -> Option<&'static Builtin> {
    BUILTINS
        .iter()
        .find(|(name, _)| *name == id)
        .map(|(_, builtin)| builtin)
}

/// The first model a provider declares, if any.
///
/// Pi names the model in its "no api specified" sentence, because the
/// api can be set per model as well as per provider.
fn first_model_id(config: &ProviderConfig) -> Option<&str> {
    config.models.iter().find_map(|model| model.id.as_deref())
}

/// 这个 provider 的**缺省 api**（`models.json` 省略 `api` 时用）。
///
/// Pi 的口径：命中内置 provider 时 api **有缺省值**（来自 Pi 的内置目录）
/// —— `provider-composer.js:52` 读的就是那一行 `defaults?.api`；只有
/// **自定义** provider 才必须写 `api`。
///
/// nini 的查表顺序：
///
///   1. nini 自己的 9 个原生实现 —— 用 `BUILTINS` 里的方言；
///   2. Pi 的 28 个薄壳 —— 用 `provider_registry` 表里的方言；
///   3. 其它（用户自己起的名字）—— **没有**缺省，必须写 `"api"`。
///
/// 1 与 2 不能互换：注册表里 `openai` 的方言是 `openai-responses`，而 nini 的
/// `openai` 说的是 `openai-completions`（`BUILTINS` 的口径，也是
/// `provider_factory.rs` 里 `openai` 分支实际用的那个实现）。
fn default_api_of(id: &str) -> Option<&'static str> {
    if let Some(builtin) = builtin_of(id) {
        return Some(builtin.api);
    }
    thin_shell_entry_of(id).map(|entry| entry.api)
}

/// A thin shell's registry entry — one of Pi's provider names whose
/// protocol nini already implements (the table in
/// `nini_ai::provider_registry`).
fn thin_shell_entry_of(id: &str) -> Option<&'static ProviderEntry> {
    provider_registry::find(id).filter(|entry| provider_registry::is_thin_shell(entry.id))
}

/// provider 级请求头（`models.json` 的 `headers`）。
///
/// 值**照抄**，不解析成配置值：Pi 用 `resolveHeadersOrThrow` 解析
/// （`provider-composer.js:311`），本轮 nini 不做——`!command` 在 nini 的
/// 其它地方（base URL）被明确拒绝执行，头值也不该例外。
///
/// **已知差异**（记在案）：Pi 的头值支持 `$VAR` / `!cmd`，nini 把它们当
/// 普通字符串发出去。
fn provider_headers_of(config: &ProviderConfig) -> Vec<(String, String)> {
    config
        .headers
        .iter()
        .flatten()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// model 级覆盖表：按 `models[].id` 组装，**并**把 provider 级的
/// `modelOverrides` 合进来。
///
/// # Pi 的口径（可复算）
///
/// Pi 有两层「model 级」声明：
///
///   * `models[]` 里那条模型自己的声明（`ModelDefinitionSchema`，
///     `model-config.js:139-153`）；
///   * provider 级的 `modelOverrides`（`ModelOverrideSchema`，
///     `model-config.js:154-171`），**按模型 id** 索引。
///
/// Pi 把第二层**应用在第一层之上**：`composeModelProvider` 的 `getModels`
/// 逐个模型地问一次 `config?.modelOverrides?.[model.id]`，有就
/// `applyModelOverride(model, override)`（`provider-composer.js:303-306`），
/// 而 `applyModelOverride`（`provider-composer.js:22-47`）逐项合成：
///
///   * **`thinkingLevelMap`：按档位合并**——
///     `{...model.thinkingLevelMap, ...override.thinkingLevelMap}`
///     （`provider-composer.js:27-29`）：override 赢它写了的那些档位，
///     模型自己写的档位留着；
///   * **`samplingParams`：按 key 合并**——
///     `{...model.samplingParams, ...override.samplingParams}`
///     （`provider-composer.js:42-44`）；
///   * **`compat`：按 key 合并**——`mergeCompat(model.compat,
///     override.compat)`（`provider-composer.js:45`，`mergeCompat` 本体在
///     `provider-composer.js:5-21`，第一句就是 `{...base, ...override}`）。
///     注意：Pi 的 compat 也是**合并**，不是整块替换；
///   * **`headers`：同名 key 覆盖**，而且方向是 **`models[]` 赢**——
///     `rawModelHeaders`（`provider-composer.js:274-283`）的展开顺序是
///     `{...config?.modelOverrides?.[model.id]?.headers, ...definition?.headers,
///     ...extensionModel?.headers}`（`provider-composer.js:277-281`），后展开的
///     赢，所以 `models[]` 里写的头压过 `modelOverrides` 里的同名头。
///     （Pi 自己在 `provider-composer.js:296-297` 说 modelOverrides 是
///     「最上面一层」，那说的是**模型定义**这一层；请求头是 `rawModelHeaders`
///     单独算的，顺序以它为准。）
///
/// `baseUrl` 只有 `models[]` 有（`ModelDefinitionSchema.baseUrl?`，
/// `model-config.js:143`；`ModelOverrideSchema` 里没有这一项），所以 model 级
/// base URL 不会被 `modelOverrides` 改写。
pub fn model_overrides_of(
    config: &ProviderConfig,
) -> std::collections::BTreeMap<String, ModelOverride> {
    let mut map = std::collections::BTreeMap::new();
    for model in &config.models {
        let Some(id) = model
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let mut entry = ModelOverride::default();
        if let Some(headers) = &model.headers {
            entry.headers = headers
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
        }
        if let Some(base_url) = model
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            entry.base_url = Some(base_url.to_string());
        }
        // 模型自己声明的那几项（D5）：思考档位、采样参数、方言开关。
        entry.thinking_level_map = model.thinking_level_map.clone();
        entry.sampling_params = model.sampling_params.clone();
        entry.compat = model.compat.clone();
        // provider 级的 `modelOverrides` 覆盖它（Pi 的口径，见上面的注释）。
        if let Some(over) = config.model_overrides.as_ref().and_then(|m| m.get(id)) {
            entry.headers = merge_model_headers(over.headers.as_ref(), &entry.headers);
            entry.thinking_level_map = merge_thinking_level_map(
                entry.thinking_level_map.as_ref(),
                over.thinking_level_map.as_ref(),
            );
            entry.sampling_params = merge_sampling_params(
                entry.sampling_params.as_ref(),
                over.sampling_params.as_ref(),
            );
            entry.compat = merge_compat(entry.compat.as_ref(), over.compat.as_ref());
        }
        map.insert(id.to_string(), entry);
    }
    // `modelOverrides` 里那些 `models[]` 没写的模型 id：Pi 照样应用
    // （`provider-composer.js:303-306` 问的是「这个模型有没有 override」，
    // 不是「这个模型是不是在 `models[]` 里」），所以它们也进表。
    for (id, over) in config.model_overrides.iter().flatten() {
        if map.contains_key(id) {
            continue;
        }
        let mut entry = ModelOverride::default();
        entry.headers = over
            .headers
            .iter()
            .flatten()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        entry.thinking_level_map = over.thinking_level_map.clone();
        entry.sampling_params = over.sampling_params.clone();
        entry.compat = over.compat.clone();
        map.insert(id.clone(), entry);
    }
    map
}

/// model 级请求头的合并（Pi 的 `rawModelHeaders`）。
///
/// Pi 的展开顺序是 `{...modelOverrides[id].headers, ...models[].headers}`
/// （`provider-composer.js:277-281`）——**`models[]` 的头赢**（同名 key）。
/// `definition` 是 `models[]` 那一份，`over` 是 `modelOverrides` 那一份。
fn merge_model_headers(
    over: Option<&std::collections::BTreeMap<String, String>>,
    definition: &[(String, String)],
) -> Vec<(String, String)> {
    let mut merged: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for (name, value) in over.into_iter().flatten() {
        merged.insert(name.clone(), value.clone());
    }
    for (name, value) in definition {
        merged.insert(name.clone(), value.clone());
    }
    merged.into_iter().collect()
}

/// `thinkingLevelMap` 的合并（Pi 的 `applyModelOverride`）。
///
/// Pi：`{...model.thinkingLevelMap, ...override.thinkingLevelMap}`
/// （`provider-composer.js:27-29`）——override 赢它写了的那些档位。
///
/// **已知差异**：Pi 的档位值可以是 `null`（那个档位**不支持**），
/// 而 nini 的解析层用 `Option<String>`，`None` 同时表示「没写」和
/// 「写的是 null」——所以 nini 分不出这两种，合并时 `None` 一律当
/// 「没写」（底层的值留着）。
fn merge_thinking_level_map(
    base: Option<&ThinkingLevelMap>,
    over: Option<&ThinkingLevelMap>,
) -> Option<ThinkingLevelMap> {
    let (base, over) = match (base, over) {
        (None, None) => return None,
        (base, over) => (base, over),
    };
    let pick = |o: Option<String>, b: Option<String>| o.or(b);
    Some(ThinkingLevelMap {
        off: pick(
            over.and_then(|m| m.off.clone()),
            base.and_then(|m| m.off.clone()),
        ),
        minimal: pick(
            over.and_then(|m| m.minimal.clone()),
            base.and_then(|m| m.minimal.clone()),
        ),
        low: pick(
            over.and_then(|m| m.low.clone()),
            base.and_then(|m| m.low.clone()),
        ),
        medium: pick(
            over.and_then(|m| m.medium.clone()),
            base.and_then(|m| m.medium.clone()),
        ),
        high: pick(
            over.and_then(|m| m.high.clone()),
            base.and_then(|m| m.high.clone()),
        ),
        xhigh: pick(
            over.and_then(|m| m.xhigh.clone()),
            base.and_then(|m| m.xhigh.clone()),
        ),
        max: pick(
            over.and_then(|m| m.max.clone()),
            base.and_then(|m| m.max.clone()),
        ),
    })
}

/// `samplingParams` 的合并（Pi 的 `applyModelOverride`）。
///
/// Pi：`{...model.samplingParams, ...override.samplingParams}`
/// （`provider-composer.js:42-44`）——override 赢它写了的那些 key。
fn merge_sampling_params(
    base: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
    over: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
) -> Option<std::collections::BTreeMap<String, serde_json::Value>> {
    match (base, over) {
        (None, None) => None,
        (base, over) => {
            let mut merged = base.cloned().unwrap_or_default();
            if let Some(over) = over {
                merged.extend(over.clone());
            }
            Some(merged)
        }
    }
}

/// `compat` 的合并（Pi 的 `mergeCompat`）。
///
/// Pi：`{...base, ...override}`（`provider-composer.js:8`）——override 赢它写了
/// 的那些 key。Pi 另外对四个嵌套的路由参数做深一层的合并
/// （`provider-composer.js:12-19`），那四个 nini 没有建模。
fn merge_compat(
    base: Option<&ProviderCompat>,
    over: Option<&ProviderCompat>,
) -> Option<ProviderCompat> {
    match (base, over) {
        (None, None) => None,
        (base, over) => Some(ProviderCompat {
            max_tokens_field: over
                .and_then(|c| c.max_tokens_field.clone())
                .or_else(|| base.and_then(|c| c.max_tokens_field.clone())),
            supports_store: over
                .and_then(|c| c.supports_store)
                .or_else(|| base.and_then(|c| c.supports_store)),
        }),
    }
}

/// 这个 provider 的 **model 级** compat（合成成一个）。
///
/// Pi 的 compat 是**按模型**的，而 nini 的方言描述符是**按 provider** 的，
/// 所以这里把这个 provider 各个模型声明的 model 级 compat 合成一个：
/// 顺序是 `models[]` 的声明顺序（后声明的 key 赢，与 Pi 的展开语义一致），
/// 然后是 `modelOverrides` 里那些 `models[]` 没写的 id（按 id 排序）。
///
/// **已知限制**：nini 一个 provider 只有一份方言描述符，所以一个模型的
/// model 级 compat 也会落到这个 provider 的其它模型上——Pi 的「按模型
/// 区分」要等 nini 的方言描述符也按模型走（本轮 `nini_ai::openai` 不在
/// 改动范围内）。
fn model_level_compat_of(
    config: &ProviderConfig,
    table: &std::collections::BTreeMap<String, ModelOverride>,
) -> Option<ProviderCompat> {
    let mut ids: Vec<&str> = Vec::new();
    for model in &config.models {
        if let Some(id) = model
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            ids.push(id);
        }
    }
    if let Some(overrides) = &config.model_overrides {
        for id in overrides.keys() {
            if !ids.iter().any(|seen| *seen == id.as_str()) {
                ids.push(id.as_str());
            }
        }
    }
    let mut merged: Option<ProviderCompat> = None;
    for id in ids {
        let Some(compat) = table.get(id).and_then(|entry| entry.compat.as_ref()) else {
            continue;
        };
        merged = merge_compat(merged.as_ref(), Some(compat));
    }
    merged
}

/// 把 `models.json` 的 `authHeader` 变成 provider builder 要的 `&'static str`。
///
/// provider 侧的覆盖表（`nini_ai::provider_overrides::HeaderOverrides`）存的是
/// `&'static str`，而头名是运行时从 JSON 读出来的。这里**泄漏**一次：一个
/// 进程里构造不了几个 provider，每个泄漏几十字节，换来的是不必在 provider
/// 侧再复制一份所有权。
fn leak_header_name(name: &str) -> &'static str {
    Box::leak(name.to_string().into_boxed_str())
}

/// 这个 provider 的 wire 方言差异。
///
/// 顺序：
///
///   1. **推导**（`detect_compat`：按 provider 名 + base URL 判断）——
///      薄壳必须走这一步（Together / DeepSeek / Z.ai …）；
///   2. **用户写的**（`models.json` 的 `compat`）叠在上面。
///
/// 第 2 步只认 nini 建模了的两个开关（`maxTokensField` /
/// `supportsStore`）；`compat` 里的其余字段读进来了，但没有对应物，忽略
/// （见 `nini_core::settings::ProviderCompat` 的说明）。
///
/// **只对 `openai-completions` 有意义**：Pi 的 `compat` 是三个方言的并集，
/// 而 nini 只有 OpenAI Chat Completions 这一套方言描述符
/// （`nini_ai::openai::OpenAiCompat`）。
fn compat_for(id: &str, base_url: &str, compat: Option<&ProviderCompat>) -> OpenAiCompat {
    let mut base = if provider_registry::is_thin_shell(id) {
        nini_ai::openai_compat::detect_compat(id, base_url)
    } else {
        OpenAiCompat::default()
    };
    // v0.17：本机端点（llama.cpp）需要 chat_template_kwargs 才能关思考。
    let is_local = base_url.starts_with("http://127.0.0.1")
        || base_url.starts_with("http://localhost")
        || base_url.starts_with("http://[::1]");
    base.emit_thinking_off_kwargs = is_local;
    let Some(compat) = compat else {
        return base;
    };
    let mut out = base;
    match compat.max_tokens_field.as_deref() {
        Some("max_tokens") => out.max_tokens_field = MaxTokensField::MaxTokens,
        Some("max_completion_tokens") => out.max_tokens_field = MaxTokensField::MaxCompletionTokens,
        // Pi's schema admits exactly these two literals
        // (`model-config.js:88`); anything else is not a switch nini knows.
        _ => {}
    }
    if let Some(supports_store) = compat.supports_store {
        out.supports_store = supports_store;
    }
    out
}

/// Resolve the endpoint a `models.json` entry names.
///
/// The chain, in order:
///
///   * **api**: the file's `api`, else the built-in's api (nini's own
///     nine natives, then Pi's twenty-eight thin shells), else
///     `no "api" specified`;
///   * **base URL**: the file's `baseUrl`, else the `*_BASE_URL`
///     variable the built-in branch reads, else the built-in's default
///     host, else `"baseUrl" is required`.
///
/// **The api default (D5, Pi's rule).** Pi fills the api in from its
/// own catalogue when the provider is a known one
/// (`provider-composer.js:52`, `defaults?.api`); only a **custom**
/// provider has to spell it out. nini does the same: an entry that
/// omits `api` and names a provider nini knows builds with that
/// provider's api. An entry that omits `api` and names a provider nini
/// does **not** know is refused, with a sentence that says the `api`
/// must be written — never a guess.
///
/// **The base URL order for a thin shell**: the file's `baseUrl` beats
/// the `{ID}_BASE_URL` environment variable, which beats the
/// registry's default host. The file is the most specific statement of
/// the three (it names one provider, in one file, on this machine), the
/// environment variable is next (it is the existing way to point nini
/// at a gateway), and the registry's default is the last resort (it is
/// Pi's own default host, and for a few providers there is none).
///
/// The base URL is taken **literally**. Pi resolves configuration
/// values only for credentials and headers (`provider-composer.js:241`
/// is the one `resolveConfigValueOrThrow` call for a provider's key);
/// a `baseUrl` is read as written (`provider-composer.js:53`). Resolving
/// it here would run a `!command` that Pi never runs, and would send a
/// half-expanded URL to the network.
///
/// The sentences are Pi's, verbatim: a user who compares the two
/// programs must read the same reason on both sides.
fn resolve_endpoint(
    id: &str,
    config: &ProviderConfig,
) -> Result<(String, String), ModelsJsonProviderError> {
    let builtin = builtin_of(id);

    let api = config
        .api
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| default_api_of(id).map(str::to_string))
        .ok_or_else(|| ModelsJsonProviderError {
            cause: None,
            detail: match first_model_id(config) {
                Some(model) => format!(
                    "Provider {id}, model {model}: no \"api\" specified. Set at provider or model level. \
                     nini has no built-in default api for {id}, so \"api\" must be set."
                ),
                None => format!(
                    "Provider {id}: no \"api\" specified. Set at provider or model level. \
                     nini has no built-in default api for {id}, so \"api\" must be set."
                ),
            },
        })?;

    let base_url = match config
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(base) => base.to_string(),
        None => match builtin {
            Some(builtin) => {
                let from_env = builtin
                    .base_env
                    .and_then(|var| std::env::var(var).ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                match from_env {
                    Some(base) => base,
                    None => match builtin.default_base {
                        Some(default) => default.to_string(),
                        None => {
                            // The one built-in without a default host:
                            // it has always said this, and it keeps
                            // saying it.
                            let var = builtin.base_env.unwrap_or("OPENAI_BASE_URL");
                            return Err(ModelsJsonProviderError {
                                cause: None,
                                detail: format!("{var} required for {id}"),
                            });
                        }
                    },
                }
            }
            None => match thin_shell_entry_of(id) {
                // A thin shell (one of Pi's provider names nini speaks
                // natively) declared in `models.json`: the file's
                // `baseUrl` has already been ruled out above, so the
                // environment variable and the registry's default host
                // are what is left.
                Some(entry) => {
                    let var = base_url_env_var(entry.id);
                    let from_env = std::env::var(&var)
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    match from_env.or_else(|| entry.base_url.map(str::to_string)) {
                        Some(base) => base,
                        None => {
                            return Err(ModelsJsonProviderError {
                                cause: None,
                                detail: format!(
                                    "Provider {id}: \"baseUrl\" is required when defining custom models. \
                                     Set {var}=<url> or write \"baseUrl\" in your models.json."
                                ),
                            })
                        }
                    }
                }
                None => {
                    return Err(ModelsJsonProviderError {
                        cause: None,
                        detail: format!(
                            "Provider {id}: \"baseUrl\" is required when defining custom models."
                        ),
                    })
                }
            },
        },
    };

    Ok((api, base_url))
}

/// Resolve the credential a `models.json` entry names.
///
/// `--api-key` first (it is nini's own explicit contract), then the
/// file's `apiKey` — resolved the way Pi resolves it, so `$VAR` and
/// `!cmd` mean what they mean in Pi — then the environment variable the
/// built-in provider reads, and finally Pi's
/// `No API key found for`.
///
/// **Pi's order has one step more** (`provider-composer.js:225-243`):
/// a **stored credential** first, then the file's `apiKey`, then the
/// built-in provider's environment variable. nini has **no credential
/// store** (R4's decision: nini does not keep credentials), so the
/// first step does not exist here and the order is
/// `--api-key` → the file's `apiKey` → the built-in's environment
/// variable.
///
/// A credential that is **configured but unreadable** is an error, not a
/// fallback: Pi resolves it with `resolveConfigValueOrThrow`
/// (`resolve-config-value.js:199-217`) and lets the failure through. If
/// nini fell back to the built-in's environment variable instead, a
/// typo in one file would silently send the request somewhere else.
fn resolve_credential(
    id: &str,
    config: &ProviderConfig,
    api_key_override: Option<&str>,
) -> Result<String, ModelsJsonProviderError> {
    resolve_credential_with(id, config, api_key_override, |var| std::env::var(var).ok())
}

/// The credential resolution, with the environment lookup injected.
///
/// The lookup is a parameter so the rules can be tested without mutating
/// the process environment (which the test harness shares between
/// threads) — and, more importantly, so a test can **prove** that the
/// built-in's environment variable is *not* used as a fallback: the
/// lookup can hand one out, and the resolution must still refuse it.
fn resolve_credential_with<F: Fn(&str) -> Option<String>>(
    id: &str,
    config: &ProviderConfig,
    api_key_override: Option<&str>,
    env: F,
) -> Result<String, ModelsJsonProviderError> {
    let builtin = builtin_of(id);

    // The built-in's own environment variable: the last resort before
    // `No API key found for`.
    let from_builtin_env = || {
        builtin
            .and_then(|b| {
                b.key_envs
                    .iter()
                    .find_map(|var| env(var))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            // R5: 薄壳（Pi 的 provider 名，但不是 nini 原生实现的那些）也有
            // 自己的密钥环境变量（表在 `nini_ai::provider_registry`）。用户在
            // `models.json` 里声明了一个薄壳却没写 `apiKey` 时，Pi 仍会去找
            // 那个 provider 的环境变量，nini 也要找得到。
            .or_else(|| {
                provider_registry::find(id)
                    .filter(|e| provider_registry::is_thin_shell(e.id))
                    .and_then(|e| env(e.api_key_env))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
    };

    match api_key_override {
        Some(key) if key.trim().is_empty() => Err(ModelsJsonProviderError {
            cause: None,
            detail: "--api-key was passed but is empty. Pass a real key.".to_string(),
        }),
        Some(key) => Ok(key.trim().to_string()),
        None => match config.api_key.as_deref() {
            Some(raw) => match resolve_config_value_detailed(raw) {
                Ok(key) => {
                    let key = key.trim().to_string();
                    if key.is_empty() {
                        from_builtin_env().ok_or_else(|| ModelsJsonProviderError {
                            cause: None,
                            detail: format!("No API key found for {id}."),
                        })
                    } else {
                        Ok(key)
                    }
                }
                Err(cause) => {
                    // Pi: the failure of `resolveConfigValueOrThrow` is
                    // swallowed by the authentication layer, and the user
                    // is told `No API key found for <provider>.`
                    // (`auth-guidance.js:17-19`) — **not** the reason.
                    // The reason stays in `cause`, for a diagnostic.
                    //
                    // What matters, and is *not* about wording: nini does
                    // **not** fall back to the built-in's environment
                    // variable here. Pi does not either — a value that was
                    // configured and could not be read is a failure
                    // (`provider-composer.js:239-243`), not a reason to
                    // send the request somewhere the user did not choose.
                    Err(ModelsJsonProviderError {
                        cause: Some(cause),
                        detail: format!("No API key found for {id}."),
                    })
                }
            },
            None => from_builtin_env().ok_or_else(|| ModelsJsonProviderError {
                cause: None,
                detail: format!("No API key found for {id}."),
            }),
        },
    }
}

/// Resolve a provider the user's `models.json` declares.
fn resolve_models_json_provider(
    id: &str,
    config: &ProviderConfig,
    api_key_override: Option<&str>,
) -> Result<ResolvedProvider, ModelsJsonProviderError> {
    let (api, base_url) = resolve_endpoint(id, config)?;
    let api_key = resolve_credential(id, config, api_key_override)?;
    let model_overrides = model_overrides_of(config);
    let model_compat = model_level_compat_of(config, &model_overrides);
    Ok(ResolvedProvider {
        api,
        base_url,
        api_key,
        headers: provider_headers_of(config),
        auth_header: config
            .auth_header
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(leak_header_name),
        model_overrides,
        model_compat,
    })
}

/// The warnings Pi prints for a `models.json` it could not use.
///
/// Pi collects the error of every provider it could not compose and
/// prints them under one `Warning: errors loading models.json:`
/// heading — one line per provider, at most. nini does the same, and
/// for the **user-level** file: the project-level one is a catalogue,
/// not a configuration, so a provider in it is never composed and never
/// complained about.
///
/// D5/T4: nini also adds a line of its own — **not** an error, a notice:
/// a provider that declares `oauth` is told that nini read the
/// declaration and does not implement it (see the comment at the push
/// site below).
pub fn models_json_warnings(models: &ModelsJson) -> Vec<String> {
    let mut warnings = Vec::new();
    for (id, config) in &models.providers {
        // Pi composes a provider's *models*; a provider that declares
        // none has nothing to compose and nothing to complain about.
        if config.models.is_empty() {
            continue;
        }
        if let Err(e) = resolve_endpoint(id, config) {
            warnings.push(format!("Provider \"{id}\": {}", e.detail));
        }
        // D5/T4: `oauth` 被**读进来了**，但 nini **不实现** OAuth（radius）——
        // 这是一条**提示**，不是报错：文件没有坏，坏的是 nini 没有这个能力。
        //
        // 决策依据：R4（凭据只走环境变量）与 R5（没有 radius provider）。
        // Pi 的 `oauth` 是 `ProviderConfigSchema.oauth?`（`model-config.js:182`），
        // 值是那个字面量 `"radius"`；nini 读了它，但没有任何代码路径消费它，
        // 所以**必须说出来**——一个被静默丢弃的声明，就是一份用户以为配了、
        // 其实没配的文件。
        if let Some(oauth) = config.oauth.as_deref() {
            warnings.push(format!(
                "Provider \"{id}\": \"oauth\": \"{oauth}\" was read but is not implemented by nini \
                 (nini has no OAuth/radius provider — credentials come from the environment), \
                 so this declaration has no effect."
            ));
        }
    }
    warnings
}

/// Build the provider a `models.json` entry describes.
///
/// The `api` decides which implementation speaks to it. nini implements
/// three of Pi's apis; the rest are reported the way Pi reports them.
///
/// The provider-level and per-model settings from the file are attached
/// here (`headers`, `authHeader`, `compat`, and the per-model `headers`
/// / `baseUrl`), because this is the one place where the file's entry
/// and the provider object meet.
///
/// `fallback_keys` / `fallback_base_urls` are the `--fallback-keys`
/// chain: one provider per key, the file's entry (headers, compat,
/// overrides) unchanged, only the credential and the base URL differ.
fn build_models_json_provider(
    id: &str,
    config: &ProviderConfig,
    api_key_override: Option<&str>,
    fallback_keys: &[String],
    fallback_base_urls: &[String],
) -> Result<Arc<dyn Provider>> {
    let resolved = resolve_models_json_provider(id, config, api_key_override)?;
    match resolved.api.as_str() {
        "openai-completions" => {
            // R5: 薄壳在 `models.json` 里也按同一套 wire 差异走（Pi 的
            // `detectCompat` 判定的是 provider 名 + base URL，两处都一样），
            // 而用户在文件里写的 `compat` 叠在上面。
            //
            // D5: **model 级**的 compat 也算数——Pi 的顺序是 model 级压
            // provider 级（`mergeCompat(providerConfig.compat,
            // definition.compat)`，`provider-composer.js:75`），所以这里
            // 先把两处合成一个，再交给 `compat_for`。
            let merged = merge_compat(config.compat.as_ref(), resolved.model_compat.as_ref());
            // 一把 key 一个 provider：文件里的这套配置（headers /
            // compat / overrides / authHeader）原样带着，只是换了凭据和
            // base URL。`compat` 按各自的 base URL 重新推导——它判定的
            // 就是「provider 名 + base URL」。
            let build_one = |key: &str, base: Option<&str>| -> Arc<dyn Provider> {
                let base = base.unwrap_or(resolved.base_url.as_str());
                let compat = compat_for(id, base, merged.as_ref());
                // `nini_ai::openai_compat::OpenAiCompatProvider` 只是
                // `OpenAiProvider` 的一层壳（`openai_compat.rs:10-21`），而三个
                // 覆盖 builder（`with_headers` / `with_auth_header` /
                // `with_model_overrides`）长在内层那个上，所以这里直接用内层。
                let mut provider = nini_ai::openai::OpenAiProvider::new(key)
                    .with_base_url(base.to_string())
                    .with_compat(compat)
                    .with_headers(resolved.headers.clone())
                    .with_model_overrides(resolved.model_overrides.clone());
                if let Some(name) = resolved.auth_header {
                    provider = provider.with_auth_header(name);
                }
                Arc::new(provider)
            };
            Ok(with_fallback_keys(
                &resolved.api_key,
                Some(resolved.base_url.as_str()),
                fallback_keys,
                fallback_base_urls,
                build_one,
            ))
        }
        "anthropic-messages" => {
            // 一把 key 一个 provider：文件里的这套配置（headers /
            // authHeader / overrides）原样带着，只是换了凭据和 base URL。
            let build_one = |key: &str, base: Option<&str>| -> Arc<dyn Provider> {
                let mut provider = nini_ai::anthropic::AnthropicProvider::new(key)
                    .with_base_url(base.unwrap_or(resolved.base_url.as_str()).to_string())
                    .with_headers(resolved.headers.clone())
                    .with_model_overrides(resolved.model_overrides.clone());
                if let Some(name) = resolved.auth_header {
                    provider = provider.with_auth_header(name);
                }
                Arc::new(provider)
            };
            Ok(with_fallback_keys(
                &resolved.api_key,
                Some(resolved.base_url.as_str()),
                fallback_keys,
                fallback_base_urls,
                build_one,
            ))
        }
        "openai-responses" => {
            // 一把 key 一个 provider：文件里的这套配置（headers /
            // authHeader / overrides）原样带着，只是换了凭据和 base URL。
            let build_one = |key: &str, base: Option<&str>| -> Arc<dyn Provider> {
                let mut provider = nini_ai::openai_responses::OpenAiResponsesProvider::new(key)
                    .with_base_url(base.unwrap_or(resolved.base_url.as_str()).to_string())
                    .with_headers(resolved.headers.clone())
                    .with_model_overrides(resolved.model_overrides.clone());
                if let Some(name) = resolved.auth_header {
                    provider = provider.with_auth_header(name);
                }
                Arc::new(provider)
            };
            Ok(with_fallback_keys(
                &resolved.api_key,
                Some(resolved.base_url.as_str()),
                fallback_keys,
                fallback_base_urls,
                build_one,
            ))
        }
        other => Err(ModelsJsonProviderError {
            cause: None,
            detail: format!("No API provider registered for api: {other}"),
        }
        .into()),
    }
}

/// v0.9.0: resolve the API key for a provider.
///
/// Precedence, as `--help` promises: explicit `--api-key` **overrides**
/// the environment variable.
///
/// v0.9.0 also rejects an *empty* key. `std::env::var` returns `Ok("")`
/// for a variable that is set-but-blank, which sailed past the
/// `.context(...)` check and produced a provider that sent
/// `Authorization: Bearer ` — a silent 401 with no diagnostic at all.
/// An empty key is a configuration mistake; it deserves a sentence
/// saying so, not a round trip to the server.
/// Resolve a provider's key: `--api-key` first, then the provider's
/// environment variable.
///
/// v0.10 (R2i): five providers read `std::env::var` directly instead of
/// coming through here - anthropic, deepseek, groq, mistral, cohere - so
/// `--api-key` was silently ignored for them. `nini --api-key sk-... --provider
/// anthropic` failed with "ANTHROPIC_API_KEY required for anthropic" while
/// the user was holding the key on the command line. A flag that works for
/// some providers and is invisible for the rest is worse than one that does
/// not exist: it looks like it was honoured.
fn resolve_api_key(explicit: Option<&str>, env_var: &str, provider: &str) -> Result<String> {
    if let Some(k) = explicit {
        let trimmed = k.trim();
        if trimmed.is_empty() {
            anyhow::bail!(
                "--api-key was passed but is empty. Pass a real key, or unset it \
                 and set {env_var} instead."
            );
        }
        return Ok(trimmed.to_string());
    }
    match std::env::var(env_var) {
        Ok(v) if !v.trim().is_empty() => Ok(v),
        Ok(_) => anyhow::bail!("{env_var} is set but empty. Unset it, or pass --api-key <key>."),
        Err(_) => anyhow::bail!("{env_var} required for {provider}"),
    }
}

/// Construct an `Arc<dyn Provider>` for the named backend. Reads
/// provider-specific env vars (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
/// etc.) and respects `*_BASE_URL` for gateway compatibility.
///
/// If `fallback_keys` is non-empty AND the primary provider supports
/// key rotation (`anthropic`, the built-in `openai` / `openai-compat`,
/// the thin shells, and every `openai-completions` provider the user's
/// `models.json` declares), wrap the primary + each fallback key in a
/// `FallbackProvider`. Empty/duplicate fallback keys are skipped.
///
/// v0.9.0: `api_key_override` is the `--api-key` flag. It used to be
/// dropped on the floor in `main.rs` (`api_key: _`), so the flag's help
/// text — "API key (overrides env vars)" — was simply false. Verified by
/// hand: `--api-key wrong` with a correct env var succeeded, and
/// `--api-key correct` with no env var failed with "OPENAI_API_KEY
/// required".
///
/// v0.13: `user_models` is the **user-level** `models.json` (the file in
/// the agent directory — never the project-level one). A provider it
/// declares wins over the built-in of the same name, which is what Pi
/// does: the file's `baseUrl` and `apiKey` are the ones that are used.
///
/// R5: the 28 thin shells (Pi's provider names whose protocol nini already
/// implements) are built from the table in `nini_ai::provider_registry`.
/// Their base URL comes from `{ID}_BASE_URL` or the table, their key from
/// the table's environment variable.
/// 进程级环境锁（测试用）—— **整个 crate 只有这一把**。
///
/// 见 `nini_core::paths::env_lock()`：环境变量的读写不是线程安全的。同一个测试
/// 二进制里如果有两把**互不排斥**的锁，两个 suite 就能同时改同一个环境块——
/// 一个在重建 environ，另一个在读 `NINI_AGENT_DIR`，读到的是一次撕裂的中间态。
///
/// `app.rs` 的 `p0_1_skills_tests_support::env_guard()` 与它**必须是同一把**——
/// `the_two_env_guards_are_the_same_lock` 就是钉这件事的断言。
#[cfg(test)]
pub(crate) fn env_guard() -> std::sync::MutexGuard<'static, ()> {
    nini_core::paths::env_lock()
}

pub fn build_provider(
    provider: &str,
    turns: Vec<Vec<FixtureTurn>>,
    fallback_keys: &[String],
    fallback_base_urls: &[String],
    api_key_override: Option<&str>,
    user_models: Option<&ModelsJson>,
) -> Result<Arc<dyn Provider>> {
    // v0.13: the user's own `models.json` speaks first. The eleven
    // branches below are untouched — a provider the file declares never
    // reaches them.
    if let Some(models) = user_models {
        if let Some(config) = models.providers.get(provider) {
            return build_models_json_provider(
                provider,
                config,
                api_key_override,
                fallback_keys,
                fallback_base_urls,
            );
        }
    }
    // R5: Pi 的 28 个「薄壳」provider —— 方言 nini 已经实现，缺的只是
    // 「名字 → base URL + 密钥环境变量」这条映射（表在
    // `nini_ai::provider_registry`）。
    //
    // 这一段在 `match provider` **之前**：薄壳的名字（`together`、`zai`……
    //）都不与原有的分支重名，但它们必须走自己的分支，而不能落进
    // `other =>`（unknown provider → exit 2）。
    if provider_registry::is_thin_shell(provider) {
        let entry = provider_registry::find(provider)
            .expect("薄壳表里有这个 provider（is_thin_shell 刚问过）");
        let base_url = match resolve_shell_base_url(entry) {
            Ok(base) => base,
            Err(e) => {
                // 缺 base URL 是**显式拒绝**：说清楚是哪个 provider、缺什么、
                // 怎么给，然后 exit 2。不接受静默失败，也不接受拿一个猜的
                // URL 去请求。
                eprintln!("nini: {e}");
                std::process::exit(2);
            }
        };
        return build_thin_shell(
            entry,
            base_url,
            api_key_override,
            fallback_keys,
            fallback_base_urls,
        );
    }
    match provider {
        "fixture" => Ok(Arc::new(ProgrammedProvider::from_turns(turns))),
        "anthropic" => {
            build_anthropic_with_fallbacks(api_key_override, fallback_keys, fallback_base_urls)
        }
        // v0.8.4 (bugfix): `OPENAI_BASE_URL` was previously ignored
        // — `OpenAiProvider::new(key)` hard-codes the upstream URL
        // to `https://api.openai.com`. Any user pointing the env at
        // a proxy / gateway / staging host (e.g.
        // `OPENAI_BASE_URL=http://localhost:8080`) had their
        // requests silently go to the wrong place. We previously
        // routed this through `build_with_optional_base_url`, which
        // derives `{ENV_VAR_NAME}_BASE_URL` from the API-key name —
        // but the actual env var is `OPENAI_BASE_URL`, not
        // `OPENAI_API_KEY_BASE_URL`. Inline the read instead.
        "openai" => {
            let key = resolve_api_key(api_key_override, "OPENAI_API_KEY", "openai")?;
            let base = std::env::var("OPENAI_BASE_URL").ok();
            Ok(with_fallback_keys(
                &key,
                base.as_deref(),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    Arc::new(match b {
                        Some(base) => nini_ai::openai::OpenAiProvider::new(k).with_base_url(base),
                        None => nini_ai::openai::OpenAiProvider::new(k),
                    })
                },
            ))
        }
        "openai-responses" => {
            let key = resolve_api_key(api_key_override, "OPENAI_API_KEY", "openai-responses")?;
            // 一把 key 一个 provider：这个 built-in 没有自己的 `*_BASE_URL`
            // （`BUILTINS` 里它的 `base_env` 是 `None`），所以**主** provider
            // 走它自带的默认地址；但 `--fallback-base-urls` 明确给了地址的
            // 那把回退 key 仍然用那个地址（与 built-in `openai` 的口径一致：
            // 给了 base 就用给的）。
            Ok(with_fallback_keys(
                &key,
                None,
                fallback_keys,
                fallback_base_urls,
                |k, base| -> Arc<dyn Provider> {
                    let provider = nini_ai::openai_responses::OpenAiResponsesProvider::new(k);
                    Arc::new(match base {
                        Some(base) => provider.with_base_url(base.to_string()),
                        None => provider,
                    })
                },
            ))
        }
        "openai-compat" => {
            let key = resolve_api_key(api_key_override, "OPENAI_API_KEY", "openai-compat")?;
            let primary_base = std::env::var("OPENAI_BASE_URL")
                .context("OPENAI_BASE_URL required for openai-compat")?;
            Ok(with_fallback_keys(
                &key,
                Some(primary_base.as_str()),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    let base = b.unwrap_or(primary_base.as_str());
                    Arc::new(nini_ai::openai_compat::OpenAiCompatProvider::new(base, k))
                },
            ))
        }
        "google" if api_key_override.is_some() => {
            let key = resolve_api_key(api_key_override, "GOOGLE_API_KEY", "google")?;
            let base = std::env::var("GOOGLE_BASE_URL").ok();
            Ok(with_fallback_keys(
                &key,
                base.as_deref(),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    Arc::new(match b {
                        Some(base) => nini_ai::google::GoogleProvider::with_base_url(base, k),
                        None => nini_ai::google::GoogleProvider::new(k),
                    })
                },
            ))
        }
        "google" => build_with_optional_base_url(
            "GOOGLE_API_KEY (or GEMINI_API_KEY)",
            "google",
            fallback_keys,
            fallback_base_urls,
            |key| nini_ai::google::GoogleProvider::new(key),
            |base, key| nini_ai::google::GoogleProvider::with_base_url(base, key),
        ),
        // v0.8.4 (bugfix): the second positional arg of
        // `build_with_optional_base_url` is `env_var_name`, not a
        // provider label. The original `("DEEPSEEK_API_KEY", "deepseek", ...)`
        // caused `std::env::var("deepseek")` to be looked up, which
        // is never set — every deepseek invocation hit
        // `DEEPSEEK_API_KEY required` even when the env var was
        // present. Pass the actual env var name.
        // v0.8.4 (bugfix): same env-var-derive design flaw as
        // `openai` — `build_with_optional_base_url` reads
        // `{NAME}_BASE_URL` (= `DEEPSEEK_API_KEY_BASE_URL`) instead
        // of `DEEPSEEK_BASE_URL`. Inline the read.
        "deepseek" => {
            let key = resolve_api_key(api_key_override, "DEEPSEEK_API_KEY", "deepseek")?;
            let base = std::env::var("DEEPSEEK_BASE_URL").ok();
            Ok(with_fallback_keys(
                &key,
                base.as_deref(),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    Arc::new(match b {
                        Some(base) => nini_ai::deepseek::DeepSeekProvider::with_base_url(base, k),
                        None => nini_ai::deepseek::DeepSeekProvider::new(k),
                    })
                },
            ))
        }
        "groq" => {
            let key = resolve_api_key(api_key_override, "GROQ_API_KEY", "groq")?;
            let base = std::env::var("GROQ_BASE_URL").ok();
            Ok(with_fallback_keys(
                &key,
                base.as_deref(),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    Arc::new(match b {
                        Some(base) => nini_ai::groq::GroqProvider::with_base_url(base, k),
                        None => nini_ai::groq::GroqProvider::new(k),
                    })
                },
            ))
        }
        "mistral" => {
            let key = resolve_api_key(api_key_override, "MISTRAL_API_KEY", "mistral")?;
            let base = std::env::var("MISTRAL_BASE_URL").ok();
            Ok(with_fallback_keys(
                &key,
                base.as_deref(),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    Arc::new(match b {
                        Some(base) => nini_ai::mistral::MistralProvider::with_base_url(base, k),
                        None => nini_ai::mistral::MistralProvider::new(k),
                    })
                },
            ))
        }
        "cohere" => {
            let key = resolve_api_key(api_key_override, "COHERE_API_KEY", "cohere")?;
            let base = std::env::var("COHERE_BASE_URL").ok();
            Ok(with_fallback_keys(
                &key,
                base.as_deref(),
                fallback_keys,
                fallback_base_urls,
                |k, b| -> Arc<dyn Provider> {
                    Arc::new(match b {
                        Some(base) => nini_ai::cohere::CohereProvider::with_base_url(base, k),
                        None => nini_ai::cohere::CohereProvider::new(k),
                    })
                },
            ))
        }
        other => {
            // 两类不同的失败，两句不同的提示：
            //
            //   * 「完全没听过这个 provider」——这里。
            //   * 「这个 provider 需要你补 base URL」——薄壳分支自己说
            //     （`resolve_shell_base_url`），它不会走到这里。
            //
            // 所以这句说的是「nini 不认识这个名字」，并给出两条真正的出路。
            // **一次 eprintln!** 而不是三次：多行诊断在终端上与三行无异，
            // 但「往 TUI 正在画的屏幕上写了几处」这个数字是有人守的
            // （`crates/nini-tui/tests/no_terminal_writes.rs` 的白名单），
            // 而白名单的价值在于每一条都值得看一眼，不在于数字大。
            eprintln!(
                "nini: unknown provider: {other}\n\
                 nini: nini knows these providers: {}\n\
                 nini: to use another endpoint, declare it in your models.json \
                 (a \"providers\" entry with \"baseUrl\" and \"api\").",
                known_provider_ids().join(", ")
            );
            std::process::exit(2);
        }
    }
}

/// Build the primary provider plus one provider per fallback key, and
/// wrap them in a `FallbackProvider` when there is more than one.
///
/// `make` builds one provider from a credential and a base URL (the base
/// URL is `None` when the provider has none):
///
///   * the primary gets `primary_key` and `primary_base`;
///   * each entry of `fallback_keys` gets `fallback_base_urls[i]`, or the
///     primary base URL when that entry is missing or empty.
///
/// Empty fallback keys and keys equal to the primary key are skipped.
///
/// The base URL entries are trimmed: clap splits `--fallback-base-urls`
/// on `,` without trimming the pieces, so `"u1, u2"` leaves the second
/// entry with a leading space — an invalid URL. A trimmed-empty entry
/// counts as "no base URL" and reuses the primary's.
///
/// This is the **one** place the chain is assembled: a provider that
/// supports key rotation (the anthropic one, the OpenAI-compatible
/// ones) uses it, so a new dialect does not have to re-implement the
/// rules.
fn with_fallback_keys<F>(
    primary_key: &str,
    primary_base: Option<&str>,
    fallback_keys: &[String],
    fallback_base_urls: &[String],
    make: F,
) -> Arc<dyn Provider>
where
    F: Fn(&str, Option<&str>) -> Arc<dyn Provider>,
{
    let mut providers: Vec<Arc<dyn Provider>> = vec![make(primary_key, primary_base)];

    for (i, fk) in fallback_keys.iter().enumerate() {
        let trimmed = fk.trim();
        if trimmed.is_empty() || trimmed == primary_key {
            continue;
        }
        let fbase = fallback_base_urls
            .get(i)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .or(primary_base);
        providers.push(make(trimmed, fbase));
    }
    if providers.len() == 1 {
        providers.remove(0)
    } else {
        Arc::new(nini_ai::fallback::FallbackProvider::new(providers))
    }
}

/// Anthropic-specific helper: builds the primary provider + a
/// chain of FallbackProvider instances if `fallback_keys` is non-empty.
fn build_anthropic_with_fallbacks(
    api_key_override: Option<&str>,
    fallback_keys: &[String],
    fallback_base_urls: &[String],
) -> Result<Arc<dyn Provider>> {
    let key = resolve_api_key(api_key_override, "ANTHROPIC_API_KEY", "anthropic")?;
    let base = std::env::var("ANTHROPIC_BASE_URL").ok();

    Ok(with_fallback_keys(
        &key,
        base.as_deref(),
        fallback_keys,
        fallback_base_urls,
        |k, b| Arc::new(make_anthropic(k, b)),
    ))
}

/// Generic helper: build a provider with `API_KEY` env var +
/// optional `BASE_URL` override. Avoids 6 nearly-identical branches
/// in `build_provider`.
///
/// The chain (`--fallback-keys`) is assembled here, by the shared
/// helper: one provider per key, each with its own base URL (its own
/// `--fallback-base-urls` entry, or the primary's).
fn build_with_optional_base_url<F, G, P>(
    env_var_desc: &str,
    env_var_name: &str,
    fallback_keys: &[String],
    fallback_base_urls: &[String],
    no_base: F,
    with_base: G,
) -> Result<Arc<dyn Provider>>
where
    F: Fn(String) -> P,
    G: Fn(String, String) -> P,
    P: Provider + 'static,
{
    // Special case: google auto-detects from GOOGLE_API_KEY OR GEMINI_API_KEY.
    let key = if env_var_name == "google" {
        std::env::var("GOOGLE_API_KEY").or_else(|_| std::env::var("GEMINI_API_KEY"))
    } else {
        std::env::var(env_var_name)
    }
    .context(format!("{env_var_desc} required"))?;

    let base_env = format!("{}_BASE_URL", env_var_name.to_uppercase());
    let base = std::env::var(&base_env).ok();
    Ok(with_fallback_keys(
        &key,
        base.as_deref(),
        fallback_keys,
        fallback_base_urls,
        |k, b| -> Arc<dyn Provider> {
            Arc::new(match b {
                Some(b) => with_base(b.to_string(), k.to_string()),
                None => no_base(k.to_string()),
            })
        },
    ))
}

/// Construct an `AnthropicProvider` with optional base URL override.
pub(crate) fn make_anthropic(
    key: &str,
    base: Option<&str>,
) -> nini_ai::anthropic::AnthropicProvider {
    let mut p = nini_ai::anthropic::AnthropicProvider::new(key);
    if let Some(b) = base {
        if !b.trim().is_empty() {
            p = p.with_base_url(b);
        }
    }
    p
}

/// Parse scripted turns from `NINI_TUI_FIXTURE_TURNS`.
///
/// Format: a JSON array of arrays of objects. Each inner array is one
/// agent turn's events. Each object has a `kind` field:
///   - `{"kind":"text","text":"..."}`                 → FixtureTurn::Text
///   - `{"kind":"tool","name":"bash","args":{...}}`   → FixtureTurn::ToolCall
///   - `{"kind":"stop","stop_reason":"end_turn"}`     → FixtureTurn::Stop
/// Any other shape fails the parse and the env var is ignored.
pub(crate) fn parse_scripted_turns(raw: &str) -> Option<Vec<Vec<FixtureTurn>>> {
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    let arr = parsed.as_array()?;
    let mut out: Vec<Vec<FixtureTurn>> = Vec::with_capacity(arr.len());
    for turn_value in arr {
        let turn_arr = turn_value.as_array()?;
        let mut turn: Vec<FixtureTurn> = Vec::with_capacity(turn_arr.len());
        for item in turn_arr {
            let obj = item.as_object()?;
            let kind = obj.get("kind")?.as_str()?;
            match kind {
                "text" => turn.push(FixtureTurn::Text(obj.get("text")?.as_str()?.to_string())),
                "tool" => {
                    let name = obj.get("name")?.as_str()?.to_string();
                    let args = obj.get("args").cloned().unwrap_or(serde_json::Value::Null);
                    turn.push(FixtureTurn::ToolCall { name, args });
                }
                "stop" => {
                    let stop_reason = obj
                        .get("stop_reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("end_turn")
                        .to_string();
                    turn.push(FixtureTurn::Stop {
                        stop_reason,
                        usage: Usage::default(),
                    });
                }
                _ => return None,
            }
        }
        out.push(turn);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_scripted_turns_empty_input() {
        assert!(parse_scripted_turns("").is_none());
        assert!(parse_scripted_turns("not json").is_none());
    }

    #[test]
    fn parse_scripted_turns_text_event() {
        let raw = r#"[ [{"kind":"text","text":"hi"}] ]"#;
        let parsed = parse_scripted_turns(raw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].len(), 1);
        match &parsed[0][0] {
            FixtureTurn::Text(t) => assert_eq!(t, "hi"),
            _ => panic!("expected Text"),
        }
    }

    #[test]
    fn parse_scripted_turns_tool_call() {
        let raw = r#"[ [{"kind":"tool","name":"bash","args":{"command":"ls"}}] ]"#;
        let parsed = parse_scripted_turns(raw).unwrap();
        match &parsed[0][0] {
            FixtureTurn::ToolCall { name, args } => {
                assert_eq!(name, "bash");
                assert_eq!(args["command"], "ls");
            }
            _ => panic!("expected ToolCall"),
        }
    }

    #[test]
    fn parse_scripted_turns_stop_event() {
        let raw = r#"[ [{"kind":"stop","stop_reason":"end_turn"}] ]"#;
        let parsed = parse_scripted_turns(raw).unwrap();
        match &parsed[0][0] {
            FixtureTurn::Stop { stop_reason, .. } => {
                assert_eq!(stop_reason, "end_turn");
            }
            _ => panic!("expected Stop"),
        }
    }

    #[test]
    fn parse_scripted_turns_mixed_turn() {
        let raw = r#"[
            [
                {"kind":"text","text":"first"},
                {"kind":"tool","name":"bash","args":{"command":"x"}},
                {"kind":"stop","stop_reason":"end_turn"}
            ]
        ]"#;
        let parsed = parse_scripted_turns(raw).unwrap();
        assert_eq!(parsed[0].len(), 3);
    }

    #[test]
    fn parse_scripted_turns_unknown_kind_returns_none() {
        let raw = r#"[{"kind":"weird","data":"x"}]"#;
        assert!(parse_scripted_turns(raw).is_none());
    }

    // ---- v0.9.0: `--api-key` actually overrides the env var ----
    //
    // The flag used to be dropped on the floor in `main.rs`
    // (`api_key: _`), so `--help`'s "API key (overrides env vars)" was
    // false. Verified by hand before the fix:
    //
    //   --api-key wrong   + correct env var  ->  SUCCEEDED
    //   --api-key correct + no env var      ->  "OPENAI_API_KEY required"
    //
    // Both are the opposite of what the flag promises.

    #[test]
    fn explicit_api_key_wins_over_the_env_var() {
        // SAFETY: `std::env::set_var` is **not thread-safe** (Rust's own
        // docs say so), so "no other thread touches the environment" is not
        // a property of a test — cargo runs tests in parallel threads. The
        // environment lock is what makes it true here.
        let _g = env_guard();
        unsafe { std::env::set_var("NINI_TEST_KEY", "from-env") };
        let k = resolve_api_key(Some("from-flag"), "NINI_TEST_KEY", "test").unwrap();
        assert_eq!(k, "from-flag");
    }

    #[test]
    fn env_var_is_used_when_no_flag_is_given() {
        let _g = env_guard();
        unsafe { std::env::set_var("NINI_TEST_KEY", "from-env") };
        let k = resolve_api_key(None, "NINI_TEST_KEY", "test").unwrap();
        assert_eq!(k, "from-env");
    }

    #[test]
    fn an_empty_flag_is_an_error_not_a_silent_blank_bearer_token() {
        // This is the shape that produced a silent 401 with no
        // diagnostic at all: `std::env::var` returns `Ok("")` for a
        // variable that is set-but-blank, which sailed past the old
        // `.context(...)` check and built a provider that sent
        // `Authorization: Bearer `.
        let err = resolve_api_key(Some(""), "NINI_TEST_KEY", "test").unwrap_err();
        assert!(
            err.to_string().contains("empty"),
            "error should say the key is empty, got: {err}"
        );
        let err = resolve_api_key(Some("   "), "NINI_TEST_KEY", "test").unwrap_err();
        assert!(err.to_string().contains("empty"), "whitespace is empty too");
    }

    #[test]
    fn a_blank_env_var_is_an_error() {
        let _g = env_guard();
        unsafe { std::env::set_var("NINI_TEST_KEY", "   ") };
        let err = resolve_api_key(None, "NINI_TEST_KEY", "test").unwrap_err();
        assert!(
            err.to_string().contains("set but empty"),
            "error should distinguish blank-set from unset, got: {err}"
        );
    }

    #[test]
    fn a_missing_env_var_names_the_variable() {
        let err = resolve_api_key(None, "NINI_TEST_ABSENT_KEY", "test").unwrap_err();
        assert!(
            err.to_string().contains("NINI_TEST_ABSENT_KEY"),
            "error should name the variable, got: {err}"
        );
    }

    // ---------------------------------------------------------------
    // R2i: the flag must reach every provider, not just some of them.
    //
    // `resolve_api_key` was always correct - flag first, then the
    // provider's env var, naming the right variable on failure. Five
    // providers just did not call it: anthropic, deepseek, groq, mistral
    // and cohere read `std::env::var` directly. So
    //
    //     nini --api-key sk-... --provider anthropic
    //
    // failed with "ANTHROPIC_API_KEY required for anthropic" while the
    // user was holding the key on the command line. A flag that works for
    // some providers and is invisible for the rest is worse than one that
    // does not exist: it looks like it was honoured.
    // ---------------------------------------------------------------

    /// Every provider that reaches `resolve_api_key`, with the variable it
    /// names. Kept as data so a new provider cannot be added without a row.
    const PROVIDERS: &[(&str, &str)] = &[
        ("anthropic", "ANTHROPIC_API_KEY"),
        ("openai", "OPENAI_API_KEY"),
        ("openai-responses", "OPENAI_API_KEY"),
        ("openai-compat", "OPENAI_API_KEY"),
        ("google", "GOOGLE_API_KEY"),
        ("google", "GEMINI_API_KEY"),
        ("deepseek", "DEEPSEEK_API_KEY"),
        ("groq", "GROQ_API_KEY"),
        ("mistral", "MISTRAL_API_KEY"),
        ("cohere", "COHERE_API_KEY"),
    ];

    /// Run `f` with every relevant environment variable unset, restoring
    /// them afterwards. The bug only shows when the variable is *absent*:
    /// with it set, the direct `env::var` read happened to work.
    ///
    /// # Safety
    /// `set_var`/`remove_var` are not thread-safe in Rust 2024. These tests
    /// live in this binary's own test module and use their own variable
    /// names, but the process still runs tests in parallel, so the call is
    /// guarded the way `std` documents.
    /// Every variable these tests touch, so a developer's shell cannot decide
    /// whether they pass.
    ///
    /// v0.10: `an_api_key_on_the_command_line_reaches_every_provider` only
    /// ever cleared the API-key variables. `openai-compat` also needs
    /// `OPENAI_BASE_URL`, so on a machine where it happened to be exported -
    /// `~/.bashrc:317-318` sets it here - the test passed, and in a clean
    /// environment or CI it failed on a provider the flag *does* reach. The
    /// bug was never in `--api-key`; the bug was a test whose verdict came
    /// from the ambient environment.
    ///
    /// Variables a developer's shell may export that change the outcome,
    /// mapped to the fixed value used while the assertion runs.
    ///
    /// The `*_BASE_URL` ones are given a value rather than removed, because
    /// `openai-compat` refuses to construct without one and the point of the
    /// test is `--api-key`, not `OPENAI_BASE_URL`. The credentials are
    /// removed, because those are what would mask the flag.
    ///
    /// `PI_CODING_AGENT_DIR` is here for a different reason: it points at a
    /// config directory, and nini must not be reading anybody's.
    const AMBIENT: &[(&str, Option<&str>)] = &[
        ("OPENAI_BASE_URL", Some("http://test.invalid/v1")),
        ("ANTHROPIC_BASE_URL", Some("http://test.invalid")),
        ("GOOGLE_BASE_URL", Some("http://test.invalid/v1")),
        ("DEEPSEEK_BASE_URL", Some("http://test.invalid/v1")),
        ("GROQ_BASE_URL", Some("http://test.invalid/v1")),
        ("MISTRAL_BASE_URL", Some("http://test.invalid/v1")),
        ("COHERE_BASE_URL", Some("http://test.invalid/v1")),
        ("GEMINI_API_KEY", None),
        ("PI_CODING_AGENT_DIR", None),
    ];

    /// Process-wide lock for the tests that mutate the environment.
    ///
    /// `with_env_unset` removes and restores process-global variables, and
    /// the test harness runs tests in parallel. Two of these tests touching
    /// `OPENAI_API_KEY` at once is a data race on the environment: one
    /// restores a value the other has already removed. That is the second
    /// reason the `--api-key` test had a verdict nobody could reproduce —
    /// the first was the unneutralised `OPENAI_BASE_URL`.
    ///
    /// Same shape as `nini_core::paths::agent_lock()`, which exists for the
    /// same reason on the agent directory.
    ///
    /// **2026-11-07：并入 `HOME_LOCK`（不再自己一把）。**
    /// 这个测试二进制里原本有**两把互不排斥的锁**：这里这把，和
    /// `app::p0_1_skills_tests_support::HOME_LOCK`。而
    /// `std::env::set_var` / `remove_var` **不是线程安全的**——两把锁各管各的，
    /// 两个 suite 就能同时改同一个环境块。
    /// 症状：`demo` 的 `max_tokens` 测试**偶发**拿到默认值 8192，而不是
    /// `models.json` 里声明的 32768——**不是那个测试自己算错了**，是另一个
    /// suite 正在重建环境块，`HOME` 被读成了别的值。
    /// 现在这个 crate 里的环境改动只有一把锁，与 `app.rs` 的 skills / flag
    /// 测试共用。
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        super::env_guard()
    }

    fn with_env_unset<T>(names: &[&str], f: impl FnOnce() -> T) -> T {
        // One lock for the whole block: `env_lock()` serialises every
        // environment mutation in this binary, and the sandbox below is
        // the agent directory redirected at an empty place.
        let _guard = env_guard();
        // The user's own `models.json` must not decide these tests'
        // verdicts: the agent directory is pointed at an empty sandbox
        // for the duration. (It used to be `agent_lock()` inside
        // `build()` — but `agent_lock()` and `env_lock()` are the
        // **same** mutex, and this function already holds it. Taking it
        // twice is a deadlock, not a lock.)
        let sandbox = tempfile::tempdir().unwrap();
        let saved_agent_dir = std::env::var_os("NINI_AGENT_DIR");
        unsafe { std::env::set_var("NINI_AGENT_DIR", sandbox.path()) };
        let mut all: Vec<&str> = names.to_vec();
        all.extend(AMBIENT.iter().map(|(n, _)| *n));
        let saved: Vec<(String, Option<String>)> = all
            .iter()
            .map(|n| (n.to_string(), std::env::var(n).ok()))
            .collect();
        for (n, _) in &saved {
            unsafe { std::env::remove_var(n) };
        }
        for (n, value) in AMBIENT {
            if let Some(v) = value {
                unsafe { std::env::set_var(n, v) };
            }
        }
        let out = f();
        for (n, v) in saved {
            match v {
                Some(v) => unsafe { std::env::set_var(&n, v) },
                None => unsafe { std::env::remove_var(&n) },
            }
        }
        match saved_agent_dir {
            Some(v) => unsafe { std::env::set_var("NINI_AGENT_DIR", v) },
            None => unsafe { std::env::remove_var("NINI_AGENT_DIR") },
        }
        out
    }

    fn build(provider: &str, key: Option<&str>) -> Result<Arc<dyn Provider>> {
        // The user's own `models.json` must not decide these tests'
        // verdicts: the agent directory is pointed at an empty sandbox
        // for the duration.
        // The empty agent-directory sandbox comes from `with_env_unset`,
        // which every caller of this helper goes through — see the note
        // there about why it is not taken here.
        let models = nini_core::settings::load_user_models_json();
        build_provider(provider, Vec::new(), &[], &[], key, Some(&models))
    }

    // ---- v0.13: a provider the user's `models.json` declares ----
    //
    // The file used to be a catalogue and nothing else: the provider
    // entries were read (badly — `baseUrl` and `apiKey` were dropped by
    // serde) and never *used*. A provider the user had configured was
    // in the list and unreachable.

    /// A `models.json` entry, in Pi's spelling.
    fn models_json_entry(
        base_url: Option<&str>,
        api: Option<&str>,
        api_key: Option<&str>,
    ) -> ProviderConfig {
        let mut entry = ProviderConfig::default();
        entry.base_url = base_url.map(str::to_string);
        entry.api = api.map(str::to_string);
        entry.api_key = api_key.map(str::to_string);
        entry
    }

    #[test]
    fn a_models_json_provider_wins_over_the_built_in_one() {
        // Pi's rule: the file's `baseUrl` and `apiKey` are the ones that
        // are used, even when the provider has the same name as one nini
        // ships with.
        let entry = models_json_entry(
            Some("http://models-json.invalid/v1"),
            Some("openai-completions"),
            Some("from-the-file"),
        );
        let resolved =
            resolve_models_json_provider("openai", &entry, None).expect("the file configures it");
        assert_eq!(resolved.base_url, "http://models-json.invalid/v1");
        assert_eq!(resolved.api_key, "from-the-file");
    }

    #[test]
    fn a_models_json_provider_without_a_base_url_says_base_url_is_required() {
        let entry = models_json_entry(None, Some("openai-completions"), Some("k"));
        let err = resolve_models_json_provider("my-gw", &entry, None).unwrap_err();
        assert!(
            err.detail.contains("\"baseUrl\" is required"),
            "Pi's phrase, verbatim: {}",
            err.detail
        );
    }

    #[test]
    fn a_models_json_provider_without_an_api_says_no_api_specified() {
        let entry = models_json_entry(Some("http://x.invalid/v1"), None, Some("k"));
        let err = resolve_models_json_provider("my-gw", &entry, None).unwrap_err();
        assert!(
            err.detail.contains("no \"api\" specified"),
            "Pi's phrase, verbatim: {}",
            err.detail
        );
    }

    #[test]
    fn a_built_in_google_entry_in_the_file_can_still_be_built() {
        // Pi's built-in API for google is `google-generative-ai`. nini has
        // no such implementation — its `google` speaks the
        // OpenAI-compatible protocol — so the file's `google` entry has
        // to resolve to an API nini can build, not to Pi's name for it.
        let entry = models_json_entry(
            Some("http://models-json.invalid/v1"),
            None,
            Some("from-the-file"),
        );
        let resolved = resolve_models_json_provider("google", &entry, None)
            .expect("a google entry in the file must not break the built-in google");
        assert_eq!(
            resolved.api, "openai-completions",
            "nini's google speaks the OpenAI-compatible protocol"
        );
        assert_eq!(resolved.base_url, "http://models-json.invalid/v1");
    }

    #[test]
    fn a_base_url_is_taken_literally_and_never_run_as_a_command() {
        // Pi resolves configuration values for credentials and headers
        // only (`provider-composer.js:241`); a `baseUrl` is read as
        // written (`provider-composer.js:53`). A `!command` in a base URL
        // is a URL that starts with a bang, not a shell instruction.
        let entry = models_json_entry(
            Some("!echo should-not-run"),
            Some("openai-completions"),
            Some("k"),
        );
        let resolved = resolve_models_json_provider("my-gw", &entry, None)
            .expect("the URL is taken as written");
        assert_eq!(
            resolved.base_url, "!echo should-not-run",
            "the base URL is literal — no command is run, no value is substituted"
        );
    }

    #[test]
    fn a_credential_that_is_configured_but_unreadable_is_an_error() {
        // Pi: a credential that is **configured but unreadable** is a
        // failure (`provider-composer.js:239-243` calls
        // `resolveConfigValueOrThrow`), and the user is told
        // `No API key found for <provider>.` (`auth-guidance.js:17-19`).
        //
        // The provider here is a **built-in** one (`openai`), and the
        // environment lookup hands out a perfectly good `OPENAI_API_KEY`.
        // That is the point: a value that was configured and could not be
        // read must not send the request somewhere the user did not
        // choose — not even to the built-in's own credential, which is
        // right there and would have worked.
        //
        // (With a provider that has no built-in credential there would be
        // nothing to fall back to, and the test would pass on an
        // implementation that *did* fall back. This one cannot.)
        let entry = models_json_entry(
            Some("http://x.invalid/v1"),
            Some("openai-completions"),
            Some("$NINI_A_VARIABLE_THAT_IS_NOT_SET"),
        );
        let err = resolve_credential_with("openai", &entry, None, |var| {
            (var == "OPENAI_API_KEY").then(|| "a-key-that-must-not-be-used".to_string())
        })
        .unwrap_err();
        assert_eq!(
            err.detail, "No API key found for openai.",
            "Pi's sentence, verbatim"
        );
        assert!(
            matches!(
                err.cause,
                Some(nini_core::config_value::ConfigValueError::MissingEnvVars(ref names))
                    if names == &["NINI_A_VARIABLE_THAT_IS_NOT_SET".to_string()]
            ),
            "the reason names the variable that was missing: {:?}",
            err.cause
        );
    }
    #[test]
    fn a_models_json_provider_without_a_credential_says_no_api_key_found() {
        let entry = models_json_entry(
            Some("http://x.invalid/v1"),
            Some("openai-completions"),
            None,
        );
        let err = resolve_models_json_provider("my-gw", &entry, None).unwrap_err();
        assert!(
            err.detail.contains("No API key found for"),
            "Pi's phrase, verbatim: {}",
            err.detail
        );
    }

    #[test]
    fn an_unregistered_api_is_reported_the_way_pi_reports_it() {
        let entry = models_json_entry(
            Some("http://x.invalid/v1"),
            Some("google-generative-ai"),
            Some("k"),
        );
        let err = match build_models_json_provider("my-gw", &entry, None, &[], &[]) {
            Ok(_) => panic!("an api nini does not implement must not build a provider"),
            Err(e) => e,
        };
        assert!(
            err.to_string()
                .contains("No API provider registered for api: google-generative-ai"),
            "Pi's phrase, verbatim: {err}"
        );
    }

    #[test]
    fn the_environment_variable_still_wins_over_the_default_host() {
        // v0.8.4 fixed exactly this: `OPENAI_BASE_URL` is how a user
        // points nini at a gateway, and it must not be ignored just
        // because the entry came from a file.
        with_env_unset(&["OPENAI_BASE_URL"], || {
            let entry = models_json_entry(None, None, None);
            let resolved = resolve_models_json_provider("openai", &entry, Some("k"))
                .expect("the built-in defaults fill the gaps");
            assert_eq!(resolved.base_url, "http://test.invalid/v1");
            assert_eq!(resolved.api, "openai-completions");
        });
    }

    #[test]
    fn openai_compat_keeps_the_message_it_has_always_had() {
        // It has no default host, so the environment variable is the
        // only way in — and the sentence stays the one users have read.
        with_env_unset(&["OPENAI_BASE_URL"], || {
            // The ambient table gives every `*_BASE_URL` a value; this
            // one must be **absent** for the message to be the one the
            // user gets.
            unsafe { std::env::remove_var("OPENAI_BASE_URL") };
            let entry = models_json_entry(None, Some("openai-completions"), Some("k"));
            let err = resolve_models_json_provider("openai-compat", &entry, None).unwrap_err();
            assert_eq!(err.detail, "OPENAI_BASE_URL required for openai-compat");
        });
    }

    #[test]
    fn the_api_key_on_the_command_line_wins_over_the_file() {
        let _g = env_guard();
        let entry = models_json_entry(
            Some("http://x.invalid/v1"),
            Some("openai-completions"),
            Some("from-the-file"),
        );
        let resolved =
            resolve_models_json_provider("my-gw", &entry, Some("from-the-flag")).unwrap();
        assert_eq!(resolved.api_key, "from-the-flag");
    }

    #[test]
    fn a_credential_in_the_file_is_resolved_like_pi_resolves_it() {
        // SAFETY: the variable name is this test's own.
        unsafe { std::env::set_var("NINI_TEST_MODELS_JSON_KEY", "from-the-environment") };
        let entry = models_json_entry(
            Some("http://x.invalid/v1"),
            Some("openai-completions"),
            Some("$NINI_TEST_MODELS_JSON_KEY"),
        );
        let resolved = resolve_models_json_provider("my-gw", &entry, None).unwrap();
        assert_eq!(resolved.api_key, "from-the-environment");
    }

    #[test]
    fn a_provider_the_file_does_not_declare_keeps_its_built_in_behaviour() {
        // The eleven branches are untouched: a name the file does not
        // mention still goes to them.
        //
        // `openai` and not `openai-compat`: the latter has **no default
        // base URL** (it needs `OPENAI_BASE_URL`), so whether it builds
        // depends on the environment the test happens to run in — a test
        // whose verdict depends on someone else's shell is not a test.
        let _guard = nini_core::paths::agent_lock();
        let models = nini_core::settings::load_user_models_json();
        let provider = build_provider("openai", Vec::new(), &[], &[], Some("k"), Some(&models));
        assert!(provider.is_ok(), "the built-in branch still builds it");
    }

    #[test]
    fn an_api_key_on_the_command_line_reaches_every_provider() {
        let envs: Vec<&str> = PROVIDERS.iter().map(|(_, e)| *e).collect();
        with_env_unset(&envs, || {
            for (provider, env) in PROVIDERS {
                assert!(
                    build(provider, Some("sk-test-key")).is_ok(),
                    "`--api-key` was ignored for `{provider}`. With no {env} \
                     set the flag is the only source, so a failure here is \
                     the bug this test exists for."
                );
            }
        });
    }

    #[test]
    fn without_a_flag_it_still_names_the_right_variable() {
        let envs: Vec<&str> = PROVIDERS.iter().map(|(_, e)| *e).collect();
        with_env_unset(&envs, || {
            for (provider, env) in PROVIDERS {
                let err = build(provider, None)
                    .err()
                    .unwrap_or_else(|| panic!("{provider} built with no credential at all"));
                assert!(
                    err.to_string().contains(env),
                    "{provider} should name {env} in its error, got: {err}"
                );
            }
        });
    }

    #[test]
    fn an_empty_flag_is_refused_rather_than_ignored() {
        let envs: Vec<&str> = PROVIDERS.iter().map(|(_, e)| *e).collect();
        with_env_unset(&envs, || {
            let err = match build("anthropic", Some("   ")) {
                Ok(_) => panic!("an empty --api-key must not be silently treated as unset"),
                Err(e) => e,
            };
            assert!(
                err.to_string().contains("empty"),
                "and the error should say so: {err}"
            );
        });
    }

    #[test]
    fn headers_values_are_sent_verbatim_not_resolved() {
        // **A1 (revised).** The `headers` values in `models.json` are
        // carried **verbatim**: nini does not resolve `$VAR` / `!cmd`
        // in them, where Pi runs `resolveHeadersOrThrow`
        // (`provider-composer.js:311`). This is an **intentional
        // divergence**, not an oversight — `!command` is refused
        // everywhere else in nini (base URL), so a header value must
        // not be a way to smuggle a command into a request.
        //
        // The value is locked by this test: a mutation that wires the
        // value through `resolve_config_value_detailed` executes the
        // command and changes the value, which turns this red.
        let mut config = ProviderConfig::default();
        let mut headers = std::collections::BTreeMap::new();
        // A value that a resolver would turn into something **different**
        // from itself: `!echo hello` runs and yields `hello`, so a mutation
        // that wires the value through the resolver changes the header and
        // this assertion can go red.
        headers.insert("X-NINI-Header".to_string(), "!echo hello".to_string());
        config.headers = Some(headers);

        let resolved = provider_headers_of(&config);
        assert_eq!(
            resolved,
            vec![("X-NINI-Header".to_string(), "!echo hello".to_string())],
            "headers values must be sent verbatim — resolving them would run 
             `!command` and diverge from nini's own refusal policy"
        );
    }

    /// `--fallback-base-urls` entries are trimmed.
    ///
    /// clap splits the flag's value on `,` and does **not** trim the
    /// pieces, so `--fallback-base-urls "u1, u2"` leaves the second
    /// entry with a leading space. A base URL with a leading space is
    /// not a URL: the endpoint is built by string concatenation
    /// (`nini_ai::api_url::chat_completions_url`), so the request goes
    /// out to an address that cannot be parsed.
    ///
    /// A trimmed-empty entry means "no base URL" and reuses the
    /// primary's.
    #[test]
    fn a_fallback_base_url_is_trimmed() {
        let seen: std::sync::Mutex<Vec<(String, Option<String>)>> =
            std::sync::Mutex::new(Vec::new());
        with_fallback_keys(
            "primary-key",
            Some("http://primary.example"),
            &["second-key".to_string()],
            &[" http://fallback.example ".to_string()],
            |key, base| -> Arc<dyn Provider> {
                seen.lock()
                    .unwrap()
                    .push((key.to_string(), base.map(str::to_string)));
                Arc::new(nini_ai::openai::OpenAiProvider::new("unused"))
            },
        );

        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 2, "the primary and one fallback: {seen:?}");
        assert_eq!(seen[1].0, "second-key", "the fallback gets the next key");
        assert_eq!(
            seen[1].1.as_deref(),
            Some("http://fallback.example"),
            "the base URL must be trimmed: {seen:?}"
        );
    }
}
