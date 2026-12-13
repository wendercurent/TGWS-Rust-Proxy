package com.amurcanov.tgwsproxy.ui

import android.app.Activity
import android.net.Uri
import android.os.CancellationSignal
import java.io.IOException
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeout

internal suspend fun readDocument(activity: Activity, uri: Uri): ByteArray = withTimeout(12_000) {
    suspendCancellableCoroutine { continuation ->
        val signal = CancellationSignal()
        continuation.invokeOnCancellation { signal.cancel() }
        Thread({
            var raw: ByteArray? = null
            try {
                if (uri.scheme != "content") throw IOException()
                activity.contentResolver.openAssetFileDescriptor(uri, "r", signal)?.use { fd ->
                    if (fd.length > 32768) throw IOException()
                    fd.createInputStream().use { input ->
                        val scratch = ByteArray(32769)
                        try {
                            var size = 0
                            while (size < scratch.size) {
                                val n = input.read(scratch, size, scratch.size-size)
                                if (n < 0) break
                                if (n == 0 || signal.isCanceled) throw IOException()
                                size += n
                            }
                            if (size !in 1..32768) throw IOException()
                            raw = scratch.copyOf(size)
                        } finally { scratch.fill(0) }
                    }
                } ?: throw IOException()
                if (continuation.isActive) continuation.resumeWith(Result.success(raw!!)) else raw?.fill(0)
            } catch (e: Exception) {
                raw?.fill(0)
                if (continuation.isActive) continuation.resumeWith(Result.failure(e))
            }
        }, "personal-turn-document").apply { isDaemon = true }.start()
    }
}
