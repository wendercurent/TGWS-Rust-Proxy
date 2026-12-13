package com.amurcanov.tgwsproxy.ui

import android.app.Activity
import androidx.compose.runtime.*
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStoreOwner

/**
 * One edit at a time. Retain typed credentials across resizing and a trip back to
 * the instructions, without ever serializing them into a Bundle or SavedStateHandle.
 */
internal class CallInputDraft : ViewModel() {
    private var key: String? = null
    private var current: Inputs? = null

    class Inputs(initialName: String, initialServer: String, initialById: Boolean) {
        var name by mutableStateOf(initialName)
        var server by mutableStateOf(initialServer)
        var byId by mutableStateOf(initialById)
        var username by mutableStateOf("")
        var secret by mutableStateOf("")
        var paste by mutableStateOf(false)
        var text by mutableStateOf("")
        var file by mutableStateOf<ByteArray?>(null)
            private set

        fun replaceFile(bytes: ByteArray?) {
            file?.fill(0)
            file = bytes
        }

        fun clear() {
            name = ""
            server = ""
            username = ""
            secret = ""
            text = ""
            replaceFile(null)
        }
    }

    fun open(identity: String, name: String, server: String = "", byId: Boolean = false): Inputs {
        if (identity != key) {
            discard()
            key = identity
            current = Inputs(name, server, byId)
        }
        return checkNotNull(current)
    }

    fun discard() {
        current?.clear()
        current = null
        key = null
    }

    override fun onCleared() = discard()
}

@Composable
internal fun rememberCallInputDraft(activity: Activity): CallInputDraft = remember(activity) {
    // Both the app and its isolated instrumentation host use ComponentActivity.
    ViewModelProvider(activity as ViewModelStoreOwner)[CallInputDraft::class.java]
}
