export interface VerifiedCognitoUser {
  sub: string;
  tokenUse: "id" | "access";
  exp: number;
}

interface JwkKey {
  kid: string;
  kty: string;
  alg?: string;
  use?: string;
  n?: string;
  e?: string;
}

interface JwksDocument {
  keys: JwkKey[];
}

interface CachedJwks {
  fetchedAtMs: number;
  keysByKid: Map<string, CryptoKey>;
}

const MAX_JWT_BYTES = 8192;
const MAX_JWKS_KEYS = 16;
const JWKS_TTL_MS = 60 * 60 * 1000;
const CLOCK_SKEW_SECONDS = 30;

const jwksCache = new Map<string, CachedJwks>();

function base64UrlToBytes(input: string): Uint8Array {
  const normalized = input.replace(/-/g, "+").replace(/_/g, "/");
  const pad = normalized.length % 4 === 0 ? "" : "=".repeat(4 - (normalized.length % 4));
  const binary = atob(normalized + pad);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function decodeJsonSegment<T>(segment: string): T {
  const bytes = base64UrlToBytes(segment);
  const text = new TextDecoder().decode(bytes);
  return JSON.parse(text) as T;
}

async function fetchJwks(issuer: string): Promise<CachedJwks> {
  const jwksUrl = `${issuer.replace(/\/+$/, "")}/.well-known/jwks.json`;
  const response = await fetch(jwksUrl, {
    headers: { Accept: "application/json" },
  });
  if (!response.ok) {
    throw new Error(`JWKS fetch failed with status ${response.status}`);
  }
  const doc = (await response.json()) as JwksDocument;
  if (!Array.isArray(doc.keys) || doc.keys.length === 0 || doc.keys.length > MAX_JWKS_KEYS) {
    throw new Error("JWKS document is invalid or exceeds key bound");
  }

  const keysByKid = new Map<string, CryptoKey>();
  for (const jwk of doc.keys) {
    if (jwk.kty !== "RSA" || !jwk.kid || !jwk.n || !jwk.e) {
      continue;
    }
    if (jwk.alg && jwk.alg !== "RS256") {
      continue;
    }
    const key = await crypto.subtle.importKey(
      "jwk",
      {
        kty: "RSA",
        n: jwk.n,
        e: jwk.e,
        alg: "RS256",
        ext: true,
      },
      {
        name: "RSASSA-PKCS1-v1_5",
        hash: "SHA-256",
      },
      false,
      ["verify"],
    );
    keysByKid.set(jwk.kid, key);
  }

  const cached: CachedJwks = {
    fetchedAtMs: Date.now(),
    keysByKid,
  };
  jwksCache.set(issuer, cached);
  return cached;
}

async function resolveVerificationKey(issuer: string, kid: string): Promise<CryptoKey | null> {
  const now = Date.now();
  const cached = jwksCache.get(issuer);
  if (cached && now - cached.fetchedAtMs < JWKS_TTL_MS) {
    const hit = cached.keysByKid.get(kid);
    if (hit) {
      return hit;
    }
  }
  const refreshed = await fetchJwks(issuer);
  return refreshed.keysByKid.get(kid) ?? null;
}

export async function verifyCognitoJwt(
  token: string,
  expectedIssuer: string,
  expectedClientId: string,
): Promise<VerifiedCognitoUser> {
  if (!token || token.length > MAX_JWT_BYTES) {
    throw new Error("missing or oversized bearer token");
  }
  const parts = token.split(".");
  if (parts.length !== 3) {
    throw new Error("malformed JWT");
  }
  const [headerB64, payloadB64, signatureB64] = parts;

  const header = decodeJsonSegment<{ alg?: string; kid?: string }>(headerB64);
  if (header.alg !== "RS256" || !header.kid) {
    throw new Error("unsupported JWT header");
  }

  const payload = decodeJsonSegment<{
    iss?: string;
    sub?: string;
    aud?: string;
    client_id?: string;
    token_use?: string;
    exp?: number;
    nbf?: number;
  }>(payloadB64);

  if (payload.iss !== expectedIssuer) {
    throw new Error("JWT issuer mismatch");
  }
  if (typeof payload.sub !== "string" || payload.sub.length === 0 || payload.sub.length > 128) {
    throw new Error("JWT subject missing");
  }

  const tokenUse = payload.token_use;
  if (tokenUse === "id") {
    if (payload.aud !== expectedClientId) {
      throw new Error("ID token audience mismatch");
    }
  } else if (tokenUse === "access") {
    if (payload.client_id !== expectedClientId) {
      throw new Error("access token client_id mismatch");
    }
  } else {
    throw new Error("unsupported Cognito token_use");
  }

  const nowSec = Math.floor(Date.now() / 1000);
  if (typeof payload.exp !== "number" || payload.exp + CLOCK_SKEW_SECONDS <= nowSec) {
    throw new Error("JWT expired");
  }
  if (typeof payload.nbf === "number" && payload.nbf - CLOCK_SKEW_SECONDS > nowSec) {
    throw new Error("JWT not yet valid");
  }

  const key = await resolveVerificationKey(expectedIssuer, header.kid);
  if (!key) {
    throw new Error("unknown JWT signing key");
  }

  const signingInput = new TextEncoder().encode(`${headerB64}.${payloadB64}`);
  const signature = base64UrlToBytes(signatureB64);
  const valid = await crypto.subtle.verify("RSASSA-PKCS1-v1_5", key, signature, signingInput);
  if (!valid) {
    throw new Error("invalid JWT signature");
  }

  return {
    sub: payload.sub,
    tokenUse,
    exp: payload.exp,
  };
}
