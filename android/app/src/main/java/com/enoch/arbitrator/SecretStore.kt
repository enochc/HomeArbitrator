package com.enoch.arbitrator

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The server URL and token, encrypted with an AES key that lives in the
 * Android Keystore and never leaves it. The file holds only ciphertext:
 * a 12-byte IV, then AES-GCM output. Rust reads and writes it through
 * MainActivity (src/secrets.rs).
 */
class SecretStore(private val context: Context) {

    private val file = File(context.filesDir, "login.bin")

    fun load(): String? = runCatching {
        if (!file.exists()) return null
        val bytes = file.readBytes()
        if (bytes.size <= IV_BYTES) return null
        val cipher = Cipher.getInstance(TRANSFORM)
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, bytes, 0, IV_BYTES))
        String(cipher.doFinal(bytes, IV_BYTES, bytes.size - IV_BYTES), Charsets.UTF_8)
    }.getOrElse {
        // A key lost with a restore or reset can't decrypt old files.
        AppLog.warn(context, TAG, "saved login unreadable: $it")
        null
    }

    fun save(blob: String): Boolean = runCatching {
        val cipher = Cipher.getInstance(TRANSFORM)
        cipher.init(Cipher.ENCRYPT_MODE, key())
        val iv = cipher.iv
        check(iv.size == IV_BYTES)
        val tmp = File(file.parentFile, "login.bin.tmp")
        tmp.writeBytes(iv + cipher.doFinal(blob.toByteArray(Charsets.UTF_8)))
        check(tmp.renameTo(file))
        true
    }.getOrElse {
        AppLog.warn(context, TAG, "could not save login: $it")
        false
    }

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getEntry(ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    companion object {
        private const val TAG = "SecretStore"
        private const val ALIAS = "arbitrator-login"
        private const val TRANSFORM = "AES/GCM/NoPadding"
        private const val IV_BYTES = 12
    }
}
