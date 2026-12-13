package dev.wendercurent.tgws.turndiag;

import android.content.Context;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.AtomicFile;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.*;
import javax.crypto.spec.GCMParameterSpec;

/** Encrypted file and AndroidKeyStore alias belong to this installed application. */
@androidx.annotation.RequiresApi(26)
final class PersonalSecretStore implements PersonalProfiles.Storage {
    private static final String ALIAS = "tgws.personal.turn.v1";
    private static final byte[] AAD = ALIAS.getBytes(StandardCharsets.US_ASCII);
    private static final int IV_BYTES = 12, LIMIT = 2 * 1024 * 1024;
    private final AtomicFile file;

    PersonalSecretStore(Context context) {
        file = new AtomicFile(new File(context.getNoBackupFilesDir(), "personal-turn.v1"));
    }

    private static KeyStore keys() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        return ks;
    }

    private static SecretKey key(boolean create) throws Exception {
        KeyStore ks = keys();
        SecretKey existing = (SecretKey) ks.getKey(ALIAS, null);
        if (existing != null)
            return existing;
        if (!create)
            throw new IOException("key unavailable");
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec
                           .Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                           .setKeySize(256)
                           .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                           .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                           .setRandomizedEncryptionRequired(true)
                           .build());
        return generator.generateKey();
    }

    public byte[] read() throws Exception {
        FileInputStream stream;
        try {
            stream = file.openRead();
        } catch (FileNotFoundException missing) {
            if (file.getBaseFile().exists())
                throw missing;
            return null;
        }
        try (FileInputStream in = stream) {
            byte[] data = RstreamIssuer.readBounded(in, LIMIT);
            if (data.length < 1 + IV_BYTES + 16 || data[0] != 1)
                throw new IOException("invalid store");
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, key(false), new GCMParameterSpec(128, data, 1, IV_BYTES));
            cipher.updateAAD(AAD);
            return cipher.doFinal(data, 1 + IV_BYTES, data.length - 1 - IV_BYTES);
        }
    }

    public void write(byte[] raw) throws Exception {
        if (raw.length > LIMIT - 32)
            throw new IOException("store limit");
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, key(true));
        cipher.updateAAD(AAD);
        byte[] iv = cipher.getIV();
        if (iv.length != IV_BYTES)
            throw new IOException("invalid IV");
        byte[] sealed = cipher.doFinal(raw);
        FileOutputStream out = file.startWrite();
        try {
            out.write(1);
            out.write(iv);
            out.write(sealed);
            file.finishWrite(out);
        } catch (Exception failure) {
            file.failWrite(out);
            throw failure;
        } finally {
            Arrays.fill(sealed, (byte) 0);
        }
    }

    public void delete() throws Exception {
        // Destroy the key before removing backup/temp files as well.
        KeyStore ks = keys();
        if (ks.containsAlias(ALIAS))
            ks.deleteEntry(ALIAS);
        file.delete();
    }
}
