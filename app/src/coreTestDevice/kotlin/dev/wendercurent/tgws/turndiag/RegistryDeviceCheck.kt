package dev.wendercurent.tgws.turndiag

import android.content.Context
import android.os.Process
import android.os.SystemClock
import org.json.JSONObject
import java.io.File

/** Separate instrumentation processes exercise the production registry with two disposable Keystore aliases. */
internal object RegistryDeviceCheck {
    private const val IMPORT_PASSWORD = "fixture-only-first-password"
    private const val SECOND_PASSWORD = "fixture-only-second-password"
    private const val PROJECT_TOKEN = "fixture-only-project-token"
    private const val FIXTURE_PROJECT = "synthetic-project"
    private const val SECOND_NAME = "Fixture B renamed"
    private val clock = object : PersonalProfiles.Clock {
        override fun wall() = System.currentTimeMillis() / 1000
        override fun elapsed() = SystemClock.elapsedRealtime() / 1000
    }

    private fun legacy(f: DeviceFixture): JSONObject {
        val doc = JSONObject().put("version", 1).put("id", f.legacyId)
        return when (f) {
            DeviceFixture.IMPORT -> doc.put("kind", "import").put("host", "fixture.example")
                .put("expiresAt", 0).put("raw", JSONObject()
                    .put("urls", "turn:fixture.example:3478?transport=udp")
                    .put("username", "fixture-user").put("credential", IMPORT_PASSWORD).put("ttl", 3600))
            DeviceFixture.PROJECT -> doc.put("kind", "rstream").put("project", FIXTURE_PROJECT)
                .put("byId", true).put("token", PROJECT_TOKEN)
                .put("host", "synthetic.c.rstream.io").put("expiresAt", 1)
        }
    }

    private fun store(disk: RegistryDeviceDisk, issue: (() -> Unit)? = null) =
        PersonalProfiles(disk, { project, byId, token ->
            check(project == FIXTURE_PROJECT && byId && token == PROJECT_TOKEN)
            checkNotNull(issue).invoke()
            JSONObject().put("urls", "turn:synthetic.c.rstream.io:3478?transport=udp")
                .put("username", "fixture-issued").put("credential", "fixture-issued-password")
                .put("ttl", 600).toString().toByteArray()
        }, clock, PersonalProfiles.State())

    private fun inspectGrant(db: PersonalProfiles, id: String, managed: Boolean, password: String) {
        val grant = db.prepare(id, false)
        try {
            check(grant.profileId == id && grant.isManagedProjectGrant == managed)
            check(grant.credential().password == password)
        } finally {
            grant.clear()
        }
    }

    private fun document(raw: ByteArray?) = JSONObject(checkNotNull(raw).toString(Charsets.UTF_8))

    // UI fixtures never touch the app's encrypted registry, personal projects or TURN service.
    data class UiProfiles(val saved: PersonalProfiles.Info, val pair: List<PersonalProfiles.Info>)
    fun uiProfiles(): UiProfiles {
        val memory = object : PersonalProfiles.Storage {
            private var data: ByteArray? = null
            override fun read(): ByteArray? = data?.copyOf()
            override fun write(raw: ByteArray) { data = raw.copyOf() }
            override fun delete() { data = null }
        }
        val profiles = PersonalProfiles(memory, { _, _, _ -> error("unexpected issuance") }, clock, PersonalProfiles.State())
        val sample = legacy(DeviceFixture.IMPORT).getJSONObject("raw")
        val first = profiles.addImport("Домашний TURN", "generic", sample.toString().toByteArray())
        val saved = profiles.info()
        profiles.updateImport(first, sample.put("username", "updated-fixture").toString().toByteArray())
        check(profiles.get(first).expiresAt == 0L && profiles.info().id == first)
        val second = profiles.addExpress("Запасной профиль ExpressTURN для мобильного интернета и поездок",
            "relay.example:3478", "fixture", SECOND_PASSWORD)
        val pair = profiles.list()
        check(pair.size == 2 && pair.last().id == second && pair.last().selected)
        memory.delete()
        return UiProfiles(saved, pair)
    }

    private fun verifyKey(disk: RegistryDeviceDisk, f: DeviceFixture) {
        val old = document(disk.originalStillReadable())
        check(old.getInt("version") == 1 && old.getString("id") == f.legacyId)
        disk.assertCiphertext(IMPORT_PASSWORD, SECOND_PASSWORD, PROJECT_TOKEN, f.legacyId)
    }

    private fun migrate(dir: File, f: DeviceFixture) {
        val disk = RegistryDeviceDisk(dir, f)
        check(document(disk.read()).getInt("version") == 1)
        var issues = 0
        val db = store(disk) { issues++ }
        val first = db.list().single()
        check(first.id == f.legacyId && first.selected)
        check(issues == 0 && document(disk.read()).getInt("version") == 2)
        if (f == DeviceFixture.IMPORT) {
            check(first.kind == "import" && first.origin == "unknown" && first.expiresAt == 0L)
            inspectGrant(db, first.id, false, IMPORT_PASSWORD)
            check(issues == 0)
        } else {
            check(first.kind == "rstream" && first.project == FIXTURE_PROJECT && first.byId)
            inspectGrant(db, first.id, true, "fixture-issued-password")
            check(issues == 1)
        }
        val second = db.addExpress("Fixture B", "second.fixture.example:443", "fixture-b", SECOND_PASSWORD)
        check(second != first.id)
        db.rename(second, SECOND_NAME)
        db.select(first.id)
        db.select(second)
        check(db.list().size == 2 && db.info().id == second)
        // This receipt contains only the generated identifier of the synthetic second row.
        File(dir, f.name + ".receipt").writeText(second)
        verifyKey(disk, f)
    }

    private fun reopen(dir: File, f: DeviceFixture) {
        val disk = RegistryDeviceDisk(dir, f)
        val db = store(disk)
        val receipt = File(dir, f.name + ".receipt")
        val second = receipt.readText()
        check(db.list().size == 2 && db.get(f.legacyId).id == f.legacyId)
        check(db.info().id == second && db.get(second).name == SECOND_NAME)
        inspectGrant(db, second, false, SECOND_PASSWORD)
        db.delete(f.legacyId)
        check(db.info().id == second && db.list().size == 1)
        verifyKey(disk, f)
        db.delete(second)
        check(db.list().isEmpty() && !disk.hasKey() && disk.read() == null)
        disk.removeProof()
        check(receipt.delete())
    }

    fun run(context: Context, phase: String): String {
        val dir = File(context.noBackupFilesDir, "instrumentation-multi-profiles-v1")
        check(dir.canonicalFile.parentFile == context.noBackupFilesDir.canonicalFile)
        val marker = File(dir, "phase")
        val pid = Process.myPid()
        fun requireDifferentProcess(expected: String, count: Int): List<String> {
            val saved = marker.readLines()
            check(saved.size == count + 1 && saved.first() == expected)
            check(saved.drop(1).all { it.toInt() != pid })
            return saved.drop(1)
        }
        when (phase) {
            "registry-seed", "write" -> {
                check(!dir.exists() && dir.mkdir())
                for (f in DeviceFixture.values()) {
                    val disk = RegistryDeviceDisk(dir, f)
                    disk.seed(legacy(f).toString().toByteArray())
                    verifyKey(disk, f)
                }
                marker.writeText("seed\n$pid")
                return "seeded two encrypted synthetic v1 records"
            }
            "registry-migrate", "read" -> {
                val old = requireDifferentProcess("seed", 1).single()
                for (f in DeviceFixture.values()) migrate(dir, f)
                marker.writeText("migrated\n$old\n$pid")
                return "migrated both records and selected second profiles"
            }
            "registry-reopen", "delete" -> {
                requireDifferentProcess("migrated", 2)
                for (f in DeviceFixture.values()) reopen(dir, f)
                check(marker.delete() && dir.delete())
                return "reopened selections and removed both synthetic keys"
            }
            "registry-reset" -> {
                for (f in DeviceFixture.values()) {
                    val disk = RegistryDeviceDisk(dir, f)
                    disk.delete()
                    disk.removeProof()
                    val receipt = File(dir, f.name + ".receipt")
                    check(!receipt.exists() || receipt.delete())
                }
                check(!marker.exists() || marker.delete())
                check(!dir.exists() || dir.delete())
                return "synthetic fixture cleared"
            }
            else -> error("unknown phase")
        }
    }
}
