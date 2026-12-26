// OpenCode 2.5+ server plugin. Copy this file to ~/.config/opencode/plugins/
// and connect to Local Model Manager (LAN) in OpenCode. No key belongs here.
import { Model, Plugin, Provider } from "@opencode/plugin"

const providerID = Provider.ID.make("lmm-remote")
const name = "Local Model Manager (LAN)"
// Private IPv4, Tailscale (100.64.0.0/10) and private IPv6 (fc00::/7, Tailscale's included).
const address = /^http:\/\/(?:(?:10\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])|192\.168|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))\.\d{1,3}\.\d{1,3}|\[f[cd][0-9a-f]{2}:[0-9a-f:]+\])(?::\d{1,5})?(?:\/v1)?\/?$/
const levels = new Set(["off", "none", "minimal", "low", "medium", "high", "xhigh", "max"])

function variants(reasoning) {
  if (!Array.isArray(reasoning?.levels)) return []
  const toggle = reasoning.toggle === true
  const efforts = [...levels].filter(level => reasoning.levels.includes(level))
  if (efforts.length !== reasoning.levels.length) return []
  const ids = efforts.length ? efforts : toggle ? ["off", "on"] : []
  return ids.map(id => {
    const body = {}
    if (efforts.length) body.reasoning_effort = id
    if (toggle) body.chat_template_kwargs = { enable_thinking: id !== "off" && id !== "none" }
    return { id, body }
  })
}

// Treat the remote catalog strictly as data. Never import packages, settings,
// URLs, headers or arbitrary request fields from a model entry.
function readModel(row) {
  const id = row?.model_name
  const info = row?.model_info
  if (typeof id !== "string" || !/^[a-zA-Z0-9_.-]+$/.test(id) || !info?.lmm) return []
  const model = Model.Info.default(providerID, Model.ID.make(id))
  const { name, reasoning } = info.lmm
  if (typeof name === "string" && name.trim() && !/[\x00-\x1f\x7f{]/.test(name)) model.name = name
  model.capabilities = {
    tools: info.supports_function_calling === true,
    input: info.supports_vision === true ? ["text", "image"] : ["text"],
    output: ["text"],
  }
  model.variants = variants(reasoning)
  const context = info.max_input_tokens
  if (Number.isSafeInteger(context) && context > 0 && context <= 0xffffffff) {
    model.limit.context = context
    const output = info.max_output_tokens
    model.limit.output = Math.min(context, Number.isSafeInteger(output) && output > 0 ? output : model.limit.output)
  }
  return [model]
}

async function discover(ctx) {
  const connection = await ctx.integration.connection.active(providerID)
  if (!connection) return
  const credential = await ctx.integration.connection.resolve(connection)
  const url = credential?.metadata?.baseURL
  if (credential?.type !== "key" || typeof url !== "string" || !address.test(url)) return
  const endpoint = new URL(url)
  if (!address.test(endpoint.origin) || endpoint.port === "0") return
  const baseURL = endpoint.origin + "/v1"
  const response = await fetch(baseURL + "/model/info", {
    headers: { Authorization: "Bearer " + credential.key },
    redirect: "error",
    signal: AbortSignal.timeout(5000),
  })
  if (!response.ok) {
    if (response.status === 401 && !connection.status) {
      await ctx.integration.connection.status({
        integrationID: providerID, connection,
        status: { status: "needs_auth", message: "请检查 Manager 的家庭局域网访问密钥" },
      })
    }
    return
  }
  const catalog = await response.json()
  if (!Array.isArray(catalog?.data)) return
  if (connection.status) {
    await ctx.integration.connection.status({ integrationID: providerID, connection, status: undefined })
  }
  return {
    info: {
      ...Provider.Info.empty(providerID), name, integrationID: providerID,
      package: "@opencode/ai/providers/openai-compatible", settings: { baseURL },
    },
    models: catalog.data.flatMap(readModel),
    sourceConnection: connection,
  }
}

export default Plugin.define({
  id: "lmm.remote",
  async setup(ctx) {
    await ctx.integration.transform(editor => {
      editor.update(providerID, integration => { integration.name = name })
      editor.method.update({
        integrationID: providerID,
        method: {
          type: "key", label: "家庭局域网访问密钥",
          form: [{
            type: "string", key: "baseURL", title: "Manager 的家庭局域网地址",
            description: "请从 Manager 的家庭局域网页面复制 OpenAI 地址。仅在可信网络使用。",
            required: true, placeholder: "http://192.168.1.10:11500/v1", pattern: address.source,
          }],
        },
      })
    })

    let source = await discover(ctx).catch(() => undefined)
    await ctx.provider.transform(editor => {
      if (source) editor.add(source)
    })

    let busy = false
    let stopped = false
    let reloadPending = false
    async function refresh() {
      if (stopped || busy) return
      busy = true
      try {
        const next = await discover(ctx).catch(() => undefined)
        if (stopped || (!reloadPending && JSON.stringify(next) === JSON.stringify(source))) return
        source = next
        reloadPending = true
        await ctx.provider.reload()
        reloadPending = false
      } finally {
        busy = false
      }
    }

    const timer = setInterval(() => refresh().catch(() => {}), 10_000)
    return () => {
      stopped = true
      clearInterval(timer)
    }
  },
})
