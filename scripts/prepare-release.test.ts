import { describe, expect, test } from 'bun:test'
import { generateKeyPairSync } from 'node:crypto'

import {
  FORK_GITHUB_REPOSITORY,
  UPSTREAM_GITHUB_REPOSITORY,
  deriveEd25519PublicKey,
  parseReleaseTag,
  validateUpdaterConfig
} from './prepare-release.mjs'

function createTestKeyPair() {
  const { privateKey, publicKey } = generateKeyPairSync('ed25519')
  const secretSeed = Buffer.from(privateKey.export({ format: 'der', type: 'pkcs8' }).subarray(-32)).toString('base64')
  const publicBytes = Buffer.from(publicKey.export({ format: 'der', type: 'spki' }).subarray(-32)).toString('base64')
  return { secretSeed, publicBytes }
}

describe('release updater key validation', () => {
  test('derives the matching Ed25519 public key from a 32-byte base64 seed', () => {
    const pair = createTestKeyPair()
    expect(deriveEd25519PublicKey(pair.secretSeed)).toBe(pair.publicBytes)
    expect(() =>
      validateUpdaterConfig(
        { updater: { github: 'AminYabut/lore-client-boards', publicKey: pair.publicBytes } },
        { requireSecretKey: true, secretKey: pair.secretSeed }
      )
    ).not.toThrow()
  })

  test('rejects missing or mismatched updater signing keys', () => {
    const first = createTestKeyPair()
    const second = createTestKeyPair()

    expect(() =>
      validateUpdaterConfig(
        { updater: { github: 'AminYabut/lore-client-boards', publicKey: first.publicBytes } },
        { requireSecretKey: true, secretKey: '' }
      )
    ).toThrow('NSH_UPDATER_SECRET_KEY')

    expect(() =>
      validateUpdaterConfig(
        { updater: { github: 'AminYabut/lore-client-boards', publicKey: first.publicBytes } },
        { requireSecretKey: true, secretKey: second.secretSeed }
      )
    ).toThrow('does not match')

    expect(() =>
      validateUpdaterConfig({ updater: { github: 'AminYabut/lore-client-boards' } }, { requireSecretKey: false })
    ).toThrow('updater.publicKey')
  })

  test('rejects upstream ArnoChenFx/lore-client and mismatched expectedGithub repositories', () => {
    const pair = createTestKeyPair()
    expect(() =>
      validateUpdaterConfig(
        { updater: { github: UPSTREAM_GITHUB_REPOSITORY, publicKey: pair.publicBytes } },
        { requireSecretKey: false }
      )
    ).toThrow('upstream')

    expect(() =>
      validateUpdaterConfig(
        { updater: { github: 'SomeoneElse/lore-client-boards', publicKey: pair.publicBytes } },
        { requireSecretKey: false, expectedGithub: FORK_GITHUB_REPOSITORY }
      )
    ).toThrow('does not match expected repository')

    expect(() =>
      validateUpdaterConfig(
        { updater: { github: FORK_GITHUB_REPOSITORY, publicKey: pair.publicBytes } },
        { requireSecretKey: false, expectedGithub: FORK_GITHUB_REPOSITORY }
      )
    ).not.toThrow()
  })

  test('accepts only three-part stable release tags', () => {
    expect(parseReleaseTag('v0.2.24')).toBe('0.2.24')
    expect(() => parseReleaseTag('v0.2.24-rc.1')).toThrow('Invalid release tag')
  })
})
