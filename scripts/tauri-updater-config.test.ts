import { describe, expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'

interface TauriUpdaterConfig {
  endpoints: string[]
  pubkey: string
}

interface TauriConfig {
  bundle?: {
    createUpdaterArtifacts?: boolean
  }
  plugins?: {
    updater?: TauriUpdaterConfig | null
  }
}

const EXPECTED_UPDATER_ENDPOINT =
  'https://github.com/AminYabut/lore-client-boards/releases/latest/download/latest.json'
const EXPECTED_UPDATER_PUBKEY =
  'dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEVFQzdCMTU2OUM4QTE4QUUKUldTdUdJcWNWckhIN2p0N1hFeWtCdlhVNkh6aVBrcnN6QUpSdlpoaWhaSllpQkVpaXNWRXlsaDIK'

describe('Tauri updater configuration', () => {
  test('keeps a signed GitHub Releases updater configuration and artifact bundling enabled', () => {
    /*
     * Updater 插件会在 Rust 启动阶段反序列化 `plugins.updater`。字段缺失时 Tauri
     * 提供的值是 null，而插件只接受 Config 对象，因此这里锁定公开仓库的签名公钥、
     * latest.json 端点以及签名更新产物开关。
     */
    const configPath = resolve(import.meta.dir, '..', 'src-tauri', 'tauri.conf.json')
    const config = JSON.parse(readFileSync(configPath, 'utf8')) as TauriConfig
    const updater = config.plugins?.updater

    expect(config.bundle?.createUpdaterArtifacts).toBe(true)
    expect(updater).not.toBeNull()
    expect(updater).toBeDefined()
    expect(updater?.endpoints).toEqual([EXPECTED_UPDATER_ENDPOINT])
    expect(updater?.pubkey).toBe(EXPECTED_UPDATER_PUBKEY)
  })
})
