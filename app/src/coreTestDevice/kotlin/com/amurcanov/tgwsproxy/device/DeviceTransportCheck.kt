package com.amurcanov.tgwsproxy.device

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.SystemClock
import com.amurcanov.tgwsproxy.NativeProxy
import com.amurcanov.tgwsproxy.ProxyLibrary
import com.amurcanov.tgwsproxy.RouteMode
import java.io.DataInputStream
import java.net.ServerSocket
import java.net.InetAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/** Explicit Core Test instrumentation only. Three Direct controls and one CF probe, no account or saved settings. */
internal object DeviceTransportCheck {
    private val random = SecureRandom()
    private fun bytes(n: Int) = ByteArray(n).also(random::nextBytes)
    private fun little(data: ByteArray) = ByteBuffer.wrap(data).order(ByteOrder.LITTLE_ENDIAN)

    fun run(context: Context, phase: String): String {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val network = checkNotNull(cm.activeNetwork)
        val caps = checkNotNull(cm.getNetworkCapabilities(network))
        check(caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED))
        check(caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN))
        val kind = when {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> 1
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> 2
            else -> error("unsupported network")
        }
        val port = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { it.localPort }
        val key = bytes(16)
        val mode = when (phase) {
            "automatic" -> RouteMode.AUTO
            "strict" -> RouteMode.TLS_ONLY
            "transport" -> RouteMode.MANUAL
            else -> error("unknown phase")
        }
        ProxyLibrary.INSTANCE.SetRouteMode(mode.nativeCode)
        ProxyLibrary.INSTANCE.SetTcpFallbackEnabled(if (mode == RouteMode.AUTO) 1 else 0)
        NativeProxy.setStickyRouting(true)
        NativeProxy.setCfH2MediaEnabled(mode != RouteMode.MANUAL)
        NativeProxy.notifyDefaultNetwork(kind, network.networkHandle, true)
        NativeProxy.setPoolSize(0)
        NativeProxy.setCfPlainWs80(false)
        NativeProxy.setCfWs80Wifi(false)
        NativeProxy.setDisableSecure(false)
        // Pin one built-in CF domain. The manual baseline excludes H2 and TCP.
        // AUTO and TLS_ONLY also try the media path with a fresh, unauthenticated nonce.
        NativeProxy.setCfProxyConfig(true, false, "pclead.co.uk")
        val secret = key.joinToString("") { "%02x".format(it) }
        check(NativeProxy.startProxy("127.0.0.1", port, "", secret, 1) == 0)
        try {
            val dcs = if (phase == "transport") listOf(2, 2, 2, 203) else listOf(-203, 203)
            return dcs.joinToString(" | ") { dc ->
                check(cm.activeNetwork == network)
                val start = SystemClock.elapsedRealtime()
                val status = try {
                    if (probe(port, key, dc)) "resPQ" else "invalid"
                } catch (e: java.io.IOException) {
                    e.javaClass.simpleName
                }
                check(cm.activeNetwork == network)
                val role = if (dc < 0) "media" else "main"
                "network=$kind dc=$dc $role $status elapsed_ms=" + (SystemClock.elapsedRealtime() - start)
            }
        } finally {
            key.fill(0)
            NativeProxy.stopProxy()
        }
    }

    private fun cipher(seed: ByteArray, key: ByteArray): Cipher {
        val digest = MessageDigest.getInstance("SHA-256").digest(seed.copyOf(32) + key)
        return Cipher.getInstance("AES/CTR/NoPadding").apply {
            init(Cipher.ENCRYPT_MODE, SecretKeySpec(digest, "AES"), IvParameterSpec(seed, 32, 16))
        }
    }

    private fun probe(port: Int, key: ByteArray, dc: Int): Boolean {
        val init = bytes(64)
        init[0] = 0x49
        little(init).putInt(56, 0xeeeeeeee.toInt()).putShort(60, dc.toShort())
        val seed = init.copyOfRange(8, 56)
        val tx = cipher(seed, key)
        val rx = cipher(seed.reversedArray(), key)
        tx.update(init).copyInto(init, 56, 56)
        val nonce = bytes(16)
        val now = System.currentTimeMillis()
        val messageId = (now / 1000 shl 32) or ((now % 1000) * 4_000_000L)
        val request = little(ByteArray(44)).putInt(40).putLong(0).putLong(messageId)
            .putInt(20).putInt(0xbe7e8ef1.toInt()).put(nonce).array()
        Socket("127.0.0.1", port).use { socket ->
            socket.soTimeout = 18_000
            socket.getOutputStream().write(init + tx.update(request))
            val input = DataInputStream(socket.getInputStream())
            fun read(n: Int) = little(rx.update(ByteArray(n).also { input.readFully(it) }))
            val size = read(4).int
            if (size !in 76..4096 || size % 4 != 0) return false
            val frame = read(size)
            if (frame.long != 0L || frame.long == 0L || frame.int != size - 20 || frame.int != 0x05162463)
                return false
            if (!nonce.contentEquals(frame.array().copyOfRange(24, 40))) return false
            val length = frame.get(56).toInt() and 255
            if (length !in 1..64) return false
            val end = 57 + length
            val vector = (end + 3) and -4
            if (vector + 8 > size || (end until vector).any { frame.get(it) != 0.toByte() }) return false
            val count = frame.getInt(vector + 4)
            return frame.getInt(vector) == 0x1cb5c415 && count in 1..64 && vector + 8 + count * 8 == size
        }
    }
}
