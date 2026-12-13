package com.amurcanov.tgwsproxy

internal fun parseProxyPort(text: String): Int? = text.toIntOrNull()?.takeIf { it in 1..65535 }
