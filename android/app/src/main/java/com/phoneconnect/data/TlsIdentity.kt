package com.phoneconnect.data

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.math.BigInteger
import java.net.Socket
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.MessageDigest
import java.security.Principal
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import java.util.Date
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLEngine
import javax.net.ssl.X509ExtendedKeyManager
import javax.net.ssl.X509TrustManager
import javax.security.auth.x500.X500Principal

object TlsIdentity {
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val LEGACY_KEY_ALIAS = "phone_connect_client_tls_v1"
    private const val KEY_ALIAS = "phone_connect_client_tls_v2"

    fun ensureClientCertificate(): X509Certificate {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        if (ks.containsAlias(LEGACY_KEY_ALIAS)) {
            runCatching { ks.deleteEntry(LEGACY_KEY_ALIAS) }
        }
        val existing = ks.getCertificate(KEY_ALIAS) as? X509Certificate
        if (existing != null) return existing

        val now = Date()
        val tenYears = Date(now.time + 10L * 365 * 24 * 60 * 60 * 1000)
        val spec = KeyGenParameterSpec.Builder(
            KEY_ALIAS,
            KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY,
        )
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            // DIGEST_NONE is required by Conscrypt/BoringSSL (NONEwithECDSA) during TLS 1.3 mTLS client auth!
            .setDigests(
                KeyProperties.DIGEST_NONE,
                KeyProperties.DIGEST_SHA256,
                KeyProperties.DIGEST_SHA384,
                KeyProperties.DIGEST_SHA512,
            )
            .setCertificateSubject(X500Principal("CN=PhoneConnectAndroid, O=PhoneConnect"))
            .setCertificateSerialNumber(BigInteger.valueOf(System.currentTimeMillis()))
            .setCertificateNotBefore(now)
            .setCertificateNotAfter(tenYears)
            .build()

        val kpg = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE)
        kpg.initialize(spec)
        kpg.generateKeyPair()

        return ks.getCertificate(KEY_ALIAS) as X509Certificate
    }

    fun clientFingerprintSha256(): String = sha256Hex(ensureClientCertificate().encoded)

    /**
     * Builds a TLS 1.3 SSLContext presenting the AndroidKeyStore ECDSA P-256 client certificate
     * (mTLS) and verifying the Desktop server certificate's SHA-256 fingerprint (certificate pinning).
     * Pass [expectedServerFingerprint] = null only during interactive PIN pairing (TOFU).
     */
    fun buildClientSslContext(
        expectedServerFingerprint: String?,
        onServerCertObserved: ((String) -> Unit)? = null,
    ): SSLContext {
        val clientCert = ensureClientCertificate()
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        val privateKey = ks.getKey(KEY_ALIAS, null) as PrivateKey
        val certChain = arrayOf(clientCert)

        // Explicitly return our AndroidKeyStore alias regardless of empty CA hints from server.
        val keyManager = object : X509ExtendedKeyManager() {
            override fun getClientAliases(keyType: String?, issuers: Array<out Principal>?): Array<String> =
                arrayOf(KEY_ALIAS)

            override fun chooseClientAlias(
                keyType: Array<out String>?,
                issuers: Array<out Principal>?,
                socket: Socket?,
            ): String = KEY_ALIAS

            override fun chooseEngineClientAlias(
                keyType: Array<out String>?,
                issuers: Array<out Principal>?,
                engine: SSLEngine?,
            ): String = KEY_ALIAS

            override fun getServerAliases(keyType: String?, issuers: Array<out Principal>?): Array<String>? = null

            override fun chooseServerAlias(
                keyType: String?,
                issuers: Array<out Principal>?,
                socket: Socket?,
            ): String? = null

            override fun getCertificateChain(alias: String?): Array<X509Certificate>? =
                if (alias == KEY_ALIAS) certChain else null

            override fun getPrivateKey(alias: String?): PrivateKey? =
                if (alias == KEY_ALIAS) privateKey else null
        }

        val expectedLower = expectedServerFingerprint?.lowercase()
        val trustManager = object : X509TrustManager {
            override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) {}
            override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
                val leaf = chain?.firstOrNull()
                    ?: throw CertificateException("Server presented no certificate")
                val actual = sha256Hex(leaf.encoded)
                onServerCertObserved?.invoke(actual)
                if (expectedLower != null && actual != expectedLower) {
                    throw CertificateException(
                        "Server fingerprint mismatch: expected=$expectedLower actual=$actual"
                    )
                }
            }

            override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
        }

        return SSLContext.getInstance("TLSv1.3").apply {
            init(arrayOf(keyManager), arrayOf(trustManager), SecureRandom())
        }
    }

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        return digest.joinToString("") { "%02x".format(it) }
    }
}
