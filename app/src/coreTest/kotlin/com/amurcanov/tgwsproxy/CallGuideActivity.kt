package com.amurcanov.tgwsproxy

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import android.widget.Toast
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

/** Offline, script-free illustrated help. Provider sign-in always opens in the browser. */
class CallGuideActivity : Activity() {
    private lateinit var page: WebView

    override fun onCreate(savedInstanceState: Bundle?) {
        val dark = intent.getBooleanExtra("dark", false)
        if (dark) setTheme(android.R.style.Theme_Material_NoActionBar)
        super.onCreate(savedInstanceState)
        val provider = intent.getStringExtra("provider")
            ?.takeIf { it in setOf("rstream", "rstream-project", "rstream-key", "expressturn", "cloudflare", "xirsys", "generic") } ?: "rstream"
        val background = if (dark) Color.rgb(20, 27, 36) else Color.rgb(237, 244, 247)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(background)
        }
        ViewCompat.setOnApplyWindowInsetsListener(layout) { view, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            insets
        }
        WindowCompat.getInsetsController(window, layout).apply {
            isAppearanceLightStatusBars = !dark
            isAppearanceLightNavigationBars = !dark
        }
        layout.addView(Button(this).apply {
            text = "Назад к подключению"
            isAllCaps = false
            setOnClickListener { finish() }
        }, LinearLayout.LayoutParams(-1, -2))
        page = WebView(this).apply {
            setBackgroundColor(background)
            settings.allowContentAccess = false
            settings.allowFileAccess = false
            settings.blockNetworkLoads = true
            settings.builtInZoomControls = true
            settings.displayZoomControls = false
            webViewClient = object : WebViewClient() {
                // Keep the provider navigation and first step visible after the
                // initial fragment jump. Preserve explicit project/token anchors,
                // image history and restored reader positions.
                private var firstLoad = savedInstanceState == null

                override fun onPageFinished(view: WebView, url: String) {
                    if (!firstLoad) return
                    firstLoad = false
                    if (provider != "rstream-project" && provider != "rstream-key") {
                        view.post { if (view.url == url) view.scrollTo(0, 0) }
                    }
                }

                override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
                    val uri = request.url
                    if (uri.scheme == "file" && uri.path?.startsWith("/android_asset/call-guides/") == true &&
                        uri.pathSegments.none { it == ".." }) return false
                    if (uri.scheme == "https" && uri.host in providerHosts) {
                        try {
                            startActivity(Intent(Intent.ACTION_VIEW, uri))
                        } catch (_: ActivityNotFoundException) {
                            Toast.makeText(this@CallGuideActivity, "Не удалось открыть браузер", Toast.LENGTH_SHORT).show()
                        }
                    }
                    return true
                }
            }
        }
        layout.addView(page, LinearLayout.LayoutParams(-1, 0, 1f))
        setContentView(layout)
        if (savedInstanceState == null || page.restoreState(savedInstanceState) == null)
            page.loadUrl("file:///android_asset/call-guides/index.html#" + Uri.encode(provider))
    }

    override fun onSaveInstanceState(outState: Bundle) {
        page.saveState(outState)
        super.onSaveInstanceState(outState)
    }

    @Deprecated("Android Activity back navigation")
    override fun onBackPressed() {
        if (page.canGoBack()) page.goBack() else super.onBackPressed()
    }

    companion object {
        private val providerHosts = setOf("rstream.io", "www.expressturn.com", "developers.cloudflare.com",
            "dash.cloudflare.com", "xirsys.com", "docs.xirsys.com", "global.xirsys.net")
    }
}
