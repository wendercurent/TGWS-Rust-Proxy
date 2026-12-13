package com.amurcanov.tgwsproxy.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.Info
import androidx.compose.material.icons.filled.BugReport
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.amurcanov.tgwsproxy.LogEntry
import com.amurcanov.tgwsproxy.LogManager
import com.amurcanov.tgwsproxy.LogStatus
import com.amurcanov.tgwsproxy.R
import com.amurcanov.tgwsproxy.SettingsStore
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun LogsTab(settingsStore: SettingsStore) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val state by LogManager.state.collectAsStateWithLifecycle()

    val savedInfo by settingsStore.logShowInfo.collectAsStateWithLifecycle(initialValue = SettingsStore.DEFAULT_LOG_SHOW_INFO)
    val savedError by settingsStore.logShowError.collectAsStateWithLifecycle(initialValue = SettingsStore.DEFAULT_LOG_SHOW_ERROR)
    val all = savedInfo == savedError
    val filteredLogs = remember(state.entries, savedInfo, savedError) {
        if (all) state.entries else state.entries.filter { (it.priority >= 5) == savedError }
    }

    val listState = rememberLazyListState()
    var followEnd by remember(savedInfo, savedError) { mutableStateOf(true) }
    // Decide whether to follow when scrolling stops. A single native batch
    // can append many rows, so the new tail cannot identify the old position.
    LaunchedEffect(listState, savedInfo, savedError) {
        var wasScrolling = false
        snapshotFlow { listState.isScrollInProgress }.collect { scrolling ->
            if (wasScrolling && !scrolling) followEnd = !listState.canScrollForward
            wasScrolling = scrolling
        }
    }
    LaunchedEffect(filteredLogs.lastOrNull()?.key, followEnd) {
        if (filteredLogs.isEmpty()) followEnd = true
        else if (followEnd && !listState.isScrollInProgress) {
            listState.scrollToItem(filteredLogs.lastIndex)
        }
    }

    Column(modifier = Modifier.fillMaxSize().padding(start = 20.dp, end = 20.dp, top = 18.dp, bottom = 12.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(bottom = 8.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                stringResource(R.string.event_log),
                modifier = Modifier.weight(1f),
                style = MaterialTheme.typography.headlineSmall,
                color = MaterialTheme.colorScheme.onSurface
            )
            Row {
                IconButton(onClick = { LogManager.clearLogs() }) {
                    Icon(Icons.Default.Delete, contentDescription = stringResource(R.string.clear), tint = MaterialTheme.colorScheme.primary)
                }
                IconButton(enabled = filteredLogs.isNotEmpty(), onClick = {
                    val header = buildString {
                        appendLine("TG WS Proxy Diagnostic Report")
                        appendLine("Version: ${com.amurcanov.tgwsproxy.BuildConfig.VERSION_NAME} (${com.amurcanov.tgwsproxy.BuildConfig.VERSION_CODE})")
                        appendLine("Android SDK: ${android.os.Build.VERSION.SDK_INT}, ABI: ${android.os.Build.SUPPORTED_ABIS.firstOrNull() ?: "unknown"}")
                        appendLine("State: ${com.amurcanov.tgwsproxy.ProxyService.connectionState.value}, NetworkAvailable: ${com.amurcanov.tgwsproxy.ProxyService.networkAvailable.value}")
                        appendLine("---")
                    }
                    val body = filteredLogs.joinToString("\n") { "${it.message} (x${it.count})" }
                    val clipboard = context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    val clip = ClipData.newPlainText("TgWsProxy Diagnostic Report", header + body)
                    clipboard.setPrimaryClip(clip)
                    Toast.makeText(context, context.getString(R.string.copied), Toast.LENGTH_SHORT).show()
                }) {
                    Icon(Icons.Default.ContentCopy, contentDescription = stringResource(R.string.copy), tint = MaterialTheme.colorScheme.primary)
                }
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth().padding(bottom = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            LogFilterChip(stringResource(R.string.logs_all), all, true, modifier = Modifier.weight(1f)) {
                scope.launch { settingsStore.saveLogFilters(false, true, true, false) }
            }
            LogFilterChip("INFO", !all && savedInfo, true, modifier = Modifier.weight(1f)) {
                scope.launch { settingsStore.saveLogFilters(false, true, false, false) }
            }
            LogFilterChip("WARN+", !all && savedError, true, modifier = Modifier.weight(1f)) {
                scope.launch { settingsStore.saveLogFilters(false, false, true, false) }
            }
        }
        val isDark = MaterialTheme.colorScheme.surface.luminance() < 0.25f
        val terminalBg = if (isDark) AppColors.terminalBgDark else AppColors.terminalBg

        Box(
            modifier = Modifier
                .fillMaxSize()
                .clip(RoundedCornerShape(14.dp))
                .background(terminalBg)
        ) {
            val statusLabel = when {
                state.status == LogStatus.LOADING -> R.string.logs_loading
                state.status == LogStatus.FAILED -> R.string.logs_failed
                state.entries.isEmpty() -> R.string.logs_empty
                filteredLogs.isEmpty() -> R.string.logs_filtered
                else -> null
            }
            if (statusLabel != null) {
                Column(
                    Modifier.align(Alignment.Center).padding(20.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (state.status == LogStatus.LOADING) CircularProgressIndicator(color = AppColors.terminalText)
                    Text(
                        stringResource(statusLabel),
                        color = AppColors.terminalText,
                        style = MaterialTheme.typography.bodyLarge,
                    )
                    if (state.status == LogStatus.FAILED) {
                        FilledTonalButton(onClick = LogManager::retry) {
                            Text(stringResource(R.string.logs_retry))
                        }
                    }
                }
            } else LazyColumn(
                state = listState,
                modifier = Modifier.fillMaxSize().padding(16.dp),
                contentPadding = PaddingValues(bottom = 12.dp)
            ) {
                items(
                    items = filteredLogs,
                    key = { it.key }
                ) { entry ->
                    LogLine(entry)
                }
            }
        }
    }
}

@Composable
private fun LogFilterChip(
    label: String,
    selected: Boolean,
    enabled: Boolean,
    modifier: Modifier = Modifier,
    onClick: () -> Unit
) {
    Button(
        onClick = onClick,
        enabled = enabled,
        shape = RoundedCornerShape(16.dp),
        modifier = modifier.heightIn(min = 48.dp),
        contentPadding = PaddingValues(0.dp),
        colors = ButtonDefaults.buttonColors(
            containerColor = if (selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surfaceVariant,
            contentColor = if (selected) MaterialTheme.colorScheme.onPrimary else MaterialTheme.colorScheme.onSurface,
            disabledContainerColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.5f),
            disabledContentColor = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.4f)
        )
    ) {
        Text(
            label,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = if (selected) FontWeight.Bold else FontWeight.Medium
        )
    }
}

@Composable
private fun LogLine(entry: LogEntry) {
    val color = when (entry.priority) {
        6 -> AppColors.terminalRed
        5 -> AppColors.terminalOrange
        4 -> AppColors.terminalGreen
        3 -> AppColors.terminalBlue
        else -> AppColors.terminalText
    }

    Row(
        modifier = Modifier.fillMaxWidth().padding(vertical = 3.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        if (entry.count > 1) {
        Surface(
            color = AppColors.terminalCounter.copy(alpha = 0.2f),
            shape = RoundedCornerShape(12.dp),
            modifier = Modifier.defaultMinSize(minWidth = 22.dp, minHeight = 22.dp)
        ) {
            Box(
                contentAlignment = Alignment.Center,
                modifier = Modifier.padding(horizontal = 5.dp)
            ) {
                Text(
                    text = "${entry.count}",
                    color = AppColors.terminalBlue,
                    fontSize = 10.sp,
                    fontWeight = FontWeight.Bold,
                    maxLines = 1
                )
            }
        }

        Spacer(modifier = Modifier.width(6.dp))
        }
        
        val icon = when (entry.priority) {
            6 -> Icons.Default.Error
            5 -> Icons.Default.Warning
            4 -> Icons.Default.Info
            3 -> Icons.Default.BugReport
            else -> Icons.Default.Info
        }
        
        Icon(
            imageVector = icon,
            contentDescription = null,
            tint = color.copy(alpha = 0.8f),
            modifier = Modifier.size(14.dp)
        )
        
        Spacer(modifier = Modifier.width(6.dp))

        Text(
            text = entry.message,
            color = color,
            fontSize = 13.sp,
            fontFamily = FontFamily.Monospace,
            fontWeight = if (entry.isError) FontWeight.Bold else FontWeight.Normal,
            lineHeight = 19.sp,
            modifier = Modifier.weight(1f)
        )
    }
}
