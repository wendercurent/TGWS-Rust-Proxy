package com.amurcanov.tgwsproxy.ui

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.view.Window
import android.view.WindowManager.LayoutParams.FLAG_SECURE
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsFocusedAsState
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.LocalSaveableStateRegistry
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.DialogWindowProvider
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.amurcanov.tgwsproxy.R

// Several fields can protect the same window. Never clear a flag set by the host.
private data class SecureWindow(var users: Int, val owned: Boolean)
private val secureWindows = mutableMapOf<Window, SecureWindow>()

private tailrec fun Context.activityWindow(): Window? = when (this) {
    is Activity -> window
    is ContextWrapper -> baseContext.activityWindow()
    else -> null
}

@Composable
internal fun ProtectInputWindow(active: Boolean) {
    if (!active) return
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window
        ?: LocalContext.current.activityWindow() ?: return
    DisposableEffect(window) {
        val lock = secureWindows.getOrPut(window) {
            val owned = window.attributes.flags and FLAG_SECURE == 0
            if (owned) window.addFlags(FLAG_SECURE)
            SecureWindow(0, owned)
        }
        lock.users++
        onDispose {
            if (--lock.users == 0) {
                if (lock.owned) window.clearFlags(FLAG_SECURE)
                secureWindows.remove(window)
            }
        }
    }
}

/** Separate label keeps long titles readable without cutting across the rounded outline. */
@Composable
internal fun TgwsField(
    value: String,
    onValueChange: (String) -> Unit,
    label: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    readOnly: Boolean = false,
    singleLine: Boolean = true,
    minLines: Int = 1,
    maxLines: Int = if (singleLine) 1 else 6,
    isError: Boolean = false,
    hint: String? = null,
    secret: Boolean = false,
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    keyboardActions: KeyboardActions = KeyboardActions.Default,
    trailingIcon: (@Composable () -> Unit)? = null,
) {
    val colors = MaterialTheme.colorScheme
    val interactions = remember { MutableInteractionSource() }
    val focused by interactions.collectIsFocusedAsState()
    var revealed by remember(secret, enabled) { mutableStateOf(false) }
    if (secret) {
        ProtectInputWindow(value.isNotEmpty() && (!readOnly || revealed))
        val lifecycle = LocalLifecycleOwner.current.lifecycle
        DisposableEffect(lifecycle) {
            val observer = LifecycleEventObserver { _, event ->
                if (event == Lifecycle.Event.ON_PAUSE) revealed = false
            }
            lifecycle.addObserver(observer)
            onDispose { lifecycle.removeObserver(observer) }
        }
    }
    val labelColor = when {
        !enabled -> colors.onSurface.copy(alpha = 0.48f)
        isError -> colors.error
        focused -> colors.primary
        else -> colors.onSurfaceVariant
    }
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text(label, Modifier.padding(horizontal = 6.dp), style = MaterialTheme.typography.labelLarge, color = labelColor)
        val registry = if (secret) null else LocalSaveableStateRegistry.current
        CompositionLocalProvider(LocalSaveableStateRegistry provides registry) {
            OutlinedTextField(
                value = value,
                onValueChange = onValueChange,
                modifier = Modifier.fillMaxWidth().heightIn(min = 56.dp).semantics { contentDescription = label },
                enabled = enabled,
                readOnly = readOnly,
                singleLine = singleLine,
                minLines = minLines,
                maxLines = maxLines,
                isError = isError,
                shape = RoundedCornerShape(20.dp),
                interactionSource = interactions,
                keyboardOptions = if (secret) keyboardOptions.copy(keyboardType = KeyboardType.Password) else keyboardOptions,
                keyboardActions = keyboardActions,
                visualTransformation = if (secret && !revealed) PasswordVisualTransformation() else VisualTransformation.None,
                colors = OutlinedTextFieldDefaults.colors(
                    focusedContainerColor = colors.surface,
                    unfocusedContainerColor = colors.surfaceVariant.copy(alpha = 0.32f),
                    errorContainerColor = colors.errorContainer.copy(alpha = 0.22f),
                    disabledContainerColor = colors.surfaceVariant.copy(alpha = 0.18f),
                    focusedBorderColor = colors.primary,
                    unfocusedBorderColor = colors.outline.copy(alpha = 0.68f),
                ),
                trailingIcon = if (secret) {
                    {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            IconButton(enabled = enabled && value.isNotEmpty(), onClick = { revealed = !revealed }) {
                                Icon(
                                    if (revealed) Icons.Default.VisibilityOff else Icons.Default.Visibility,
                                    stringResource(
                                        if (readOnly) {
                                            if (revealed) R.string.hide_secret else R.string.show_secret
                                        } else {
                                            if (revealed) R.string.field_hide else R.string.field_show
                                        }
                                    )
                                )
                            }
                            trailingIcon?.invoke()
                        }
                    }
                } else trailingIcon,
            )
        }
        if (!hint.isNullOrBlank()) {
            Text(
                hint, Modifier.padding(horizontal = 6.dp),
                style = MaterialTheme.typography.bodySmall,
                color = if (isError) colors.error else colors.onSurfaceVariant
            )
        }
    }
}
