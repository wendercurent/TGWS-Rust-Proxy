package dev.wendercurent.tgws.turndiag

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Test-only AndroidKeyStore fixture. Neither caller nor fixture JSON can supply an alias or pathname. */
internal enum class DeviceFixture(val legacyId: String) {
    IMPORT("synthetic-existing-import"), PROJECT("synthetic-existing-project")
}

internal class RegistryDeviceDisk(directory: File, fixture: DeviceFixture) : PersonalProfiles.Storage {
    private val label = fixture.name.lowercase(java.util.Locale.ROOT)
    private val alias = "tgws.instrumentation.multi-profile.v1.$label"
    private val record = AtomicFile(File(directory, "$label.encrypted"))
    private val proof = File(directory, "$label.keyproof")

    private fun keys() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    fun hasKey() = keys().containsAlias(alias)
    private fun key() = checkNotNull(keys().getKey(alias, null) as? SecretKey)

    fun seed(legacy: ByteArray) {
        check(!hasKey() && !record.baseFile.exists() && !proof.exists())
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        val spec = KeyGenParameterSpec.Builder(
            alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        ).setKeySize(256).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build()
        generator.init(spec)
        check(generator.generateKey().encoded == null)
        write(legacy)
        // An independent ciphertext makes replacement of the key during migration observable.
        proof.writeBytes(record.baseFile.readBytes())
    }

    private fun decrypt(sealed: ByteArray): ByteArray {
        check(sealed.size >= 29 && sealed[0] == 1.toByte())
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, sealed, 1, 12))
        cipher.updateAAD(alias.toByteArray(Charsets.US_ASCII))
        return cipher.doFinal(sealed, 13, sealed.size - 13)
    }

    fun originalStillReadable() = decrypt(proof.readBytes())

    fun assertCiphertext(vararg fieldValues: String) {
        val ciphertext = record.baseFile.readBytes()
        check(ciphertext.first() == 1.toByte() && key().encoded == null)
        val stored = ciphertext.toString(Charsets.ISO_8859_1)
        check(fieldValues.none { it in stored })
    }

    override fun read(): ByteArray? {
        if (!record.baseFile.exists()) return null
        return decrypt(record.readFully())
    }

    override fun write(raw: ByteArray) {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key())
        cipher.updateAAD(alias.toByteArray(Charsets.US_ASCII))
        check(cipher.iv.size == 12)
        val out = record.startWrite()
        try {
            out.write(1)
            out.write(cipher.iv)
            out.write(cipher.doFinal(raw))
            record.finishWrite(out)
        } catch (failure: Exception) {
            record.failWrite(out)
            throw failure
        }
    }

    override fun delete() {
        if (hasKey()) keys().deleteEntry(alias)
        record.delete()
    }

    fun removeProof() {
        check(!proof.exists() || proof.delete())
    }
}
