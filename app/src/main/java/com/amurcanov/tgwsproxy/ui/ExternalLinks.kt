package com.amurcanov.tgwsproxy.ui

import android.content.Context
import android.content.Intent
import androidx.core.net.toUri

fun openUrlInBrowser(context: Context, url: String) {
    try {
        val intent = Intent(Intent.ACTION_VIEW, url.toUri())
        context.startActivity(intent)
    } catch (_: Exception) {
    }
}
