package com.amurcanov.tgwsproxy

import com.amurcanov.tgwsproxy.ui.telegramPackages
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class TelegramPackageVisibilityTest {

    @Test
    fun telegramPackagesIncludeStandaloneAndBetaWithoutDuplicates() {
        assertTrue(telegramPackages.contains("org.telegram.messenger"))
        assertTrue(telegramPackages.contains("org.telegram.messenger.web"))
        assertTrue(telegramPackages.contains("org.telegram.messenger.beta"))
        assertEquals(
            "telegramPackages must not contain duplicates",
            telegramPackages.size,
            telegramPackages.toSet().size
        )
    }

    @Test
    fun androidManifestQueriesDeclareEverySupportedTelegramPackage() {
        val manifest = listOf(
            File("src/main/AndroidManifest.xml"),
            File("app/src/main/AndroidManifest.xml"),
        ).firstOrNull { it.isFile }
            ?: error("AndroidManifest.xml not found from working dir ${File(".").absolutePath}")

        val xml = manifest.readText()
        val queriedPackages = Regex("""<package\s+android:name="([^"]+)"\s*/>""")
            .findAll(xml)
            .map { it.groupValues[1] }
            .toSet()

        val missing = telegramPackages.filterNot { it in queriedPackages }
        assertTrue(
            "AndroidManifest.xml <queries> missing packages: $missing",
            missing.isEmpty()
        )
    }
}
