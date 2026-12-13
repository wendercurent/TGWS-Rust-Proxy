package com.amurcanov.tgwsproxy.device

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.ComposeView
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.Density
import com.amurcanov.tgwsproxy.ui.*
import dev.wendercurent.tgws.turndiag.RegistryDeviceCheck
import com.amurcanov.tgwsproxy.SettingsStore
import com.amurcanov.tgwsproxy.RouteMode
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Android stops the target process for instrumentation. Run only on an idle Core Test instance. */
class ProfileScreenCheck : Instrumentation() {
    private var phase = "preview"
    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        phase = arguments?.getString("phase") ?: "preview"
        start()
    }

    // Supply an empty host for this test intent only, without loading real profiles or settings.
    override fun newActivity(cl: ClassLoader, className: String, intent: Intent): Activity {
        if (className == PersonalCallsActivity::class.java.name && intent.action == UI_ACTION)
            return ComponentActivity()
        return super.newActivity(cl, className, intent)
    }

    override fun onStart() {
        val result = Bundle()
        var host: Activity? = null
        try {
            check(targetContext.packageName == "com.amurcanov.tgwsproxy.coretest")
            if (phase == "select-auto") {
                runBlocking {
                    val store = SettingsStore(targetContext)
                    store.migrateLegacyDefaults()
                    check(store.routeMode.first() != RouteMode.TLS_ONLY)
                    store.saveRouteMode(RouteMode.AUTO)
                    check(store.routeMode.first() == RouteMode.AUTO)
                }
                result.putString("result", "Automatic selected")
                finish(Activity.RESULT_OK, result)
                return
            }
            if (phase in setOf("transport", "automatic", "strict")) {
                result.putString("result", DeviceTransportCheck.run(targetContext, phase))
                finish(Activity.RESULT_OK, result)
                return
            }
            if (phase != "preview" && phase != "ui") {
                result.putString("result", RegistryDeviceCheck.run(targetContext, phase))
                finish(Activity.RESULT_OK, result)
                return
            }
            val activity = startActivitySync(
                Intent(targetContext, PersonalCallsActivity::class.java).setAction(UI_ACTION)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            )
            host = activity
            check(activity.javaClass == ComponentActivity::class.java)
            if (phase == "preview") {
                render(activity, "active-preview") { CallsActivePreviewContent() }
                result.putString("result", "preview saved")
            } else {
                renderProfiles(activity)
                result.putString("result", "synthetic UI rendered, in-memory import and update passed")
            }
            runOnMainSync { activity.finish() }
            finish(Activity.RESULT_OK, result)
        } catch (failure: Exception) {
            runOnMainSync { host?.finish() }
            result.putString("errorClass", failure.javaClass.simpleName)
            finish(Activity.RESULT_CANCELED, result)
        }
    }

    private fun renderProfiles(activity: Activity) {
        val fixture = RegistryDeviceCheck.uiProfiles()
        val live = RouteUi("active", routed = true, busy = true, owner = fixture.saved.id, session = 1)
        val idle = RouteUi()
        check(primaryProfileAction(fixture.saved, idle) == ProfileAction.Enable)
        check(primaryProfileAction(fixture.pair.last(), live) == null)
        for (page in listOf("home", "express", "rstream", "first", "providers", "import", "saved", "update", "profiles", "small", "release", "release-compact")) {
            render(activity, page) {
                val compact = page == "small" || page == "release-compact"
                val density = if (compact) Density(activity.resources.displayMetrics.widthPixels / 320f, 1.35f)
                    else LocalDensity.current
                CompositionLocalProvider(LocalDensity provides density) {
                    TgWsProxyTheme(if (compact || page == "profiles") "dark" else "light") {
                        if (page.startsWith("release")) {
                            androidx.compose.material3.Surface {
                                Box(Modifier.fillMaxSize(), contentAlignment = androidx.compose.ui.Alignment.Center) {
                                    UpdateCard("v1.3.0") {}
                                }
                            }
                        } else if (page == "home") {
                            ConnectionTab(com.amurcanov.tgwsproxy.SettingsStore(activity), false)
                        } else CallsScaffold(false, if (page == "saved") "Профиль сохранён." else "", false, true, {}) {
                            when (page) {
                                "express", "rstream" -> ProfileInputs(activity, if (page == "express") "expressturn" else "rstream", null, false, {}) { _, _, _, _, _ -> }
                                "first" -> ProfileList(emptyList(), idle, false, {}, {}, {}, {}) { _, _ -> }
                                "providers" -> SetupChoices({}, {})
                                "import", "update" -> ImportStep(activity, false, "generic",
                                    if (page == "update") fixture.saved else null, false, {}, {}) { _, data -> data.fill(0) }
                                "saved" -> ProfileDetails(fixture.saved, idle, false, {}, {}, {}, {}, {})
                                "profiles" -> ProfileList(fixture.pair, live, false, {}, {}, {}, {}) { _, _ -> }
                                "small" -> ProfileDetails(fixture.pair.last(), live, false, {}, {}, {}, {}, {})
                            }
                        }
                    }
                }
            }
        }
    }

    private fun render(activity: Activity, name: String, content: @Composable () -> Unit) {
        val laidOut = CountDownLatch(1)
        lateinit var view: ComposeView
        runOnMainSync {
            view = ComposeView(activity)
            activity.setContentView(view)
            view.setContent {
                Box(Modifier.fillMaxSize().onGloballyPositioned { laidOut.countDown() }) { content() }
            }
        }
        check(laidOut.await(8, TimeUnit.SECONDS))
        // Wait for the settings DataStore to deliver its first value on a fresh process.
        if (name == "home") android.os.SystemClock.sleep(800)
        waitForIdleSync()
        check(view.width > 0 && view.height > 0)
        val bitmap = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
        runOnMainSync { view.draw(Canvas(bitmap)) }
        File(targetContext.cacheDir, "calls-$name.png").outputStream().use {
            check(bitmap.compress(Bitmap.CompressFormat.PNG, 100, it))
        }
        bitmap.recycle()
    }

    private companion object {
        const val UI_ACTION = "com.amurcanov.tgwsproxy.test.RENDER_PROFILES"
    }
}
