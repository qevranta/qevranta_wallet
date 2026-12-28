package net.qevranta.wallet

import android.app.Activity
import android.app.KeyguardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.view.WindowManager
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.io.ByteArrayOutputStream

/// Two small native channels, with no third-party code and no Google services:
///  - backup_file: the system document picker (Storage Access Framework)
///  - security:    device-credential prompt, device-lock check, FLAG_SECURE
class MainActivity : FlutterActivity() {

    private val backupChannel = "net.qevranta.wallet/backup_file"
    private val securityChannel = "net.qevranta.wallet/security"

    private val requestSave = 4101
    private val requestOpen = 4102
    private val requestCredential = 4103
    private val maxBytes = 64 * 1024

    private var pendingSave: MethodChannel.Result? = null
    private var pendingBytes: ByteArray? = null
    private var pendingOpen: MethodChannel.Result? = null
    private var pendingCredential: MethodChannel.Result? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        val messenger = flutterEngine.dartExecutor.binaryMessenger
        MethodChannel(messenger, backupChannel)
            .setMethodCallHandler { call, result -> handleBackup(call, result) }
        MethodChannel(messenger, securityChannel)
            .setMethodCallHandler { call, result -> handleSecurity(call, result) }
    }

    private fun dialogOpen(): Boolean =
        pendingSave != null || pendingOpen != null || pendingCredential != null

    private fun keyguard(): KeyguardManager =
        getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager

    private fun handleBackup(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "saveFile" -> {
                val name = call.argument<String>("name") ?: "qevranta-wallet-backup.zbk"
                val bytes = call.argument<ByteArray>("bytes")
                if (bytes == null) {
                    result.error("bad_args", "no bytes to save", null)
                    return
                }
                if (dialogOpen()) {
                    result.error("busy", "another dialog is open", null)
                    return
                }
                pendingSave = result
                pendingBytes = bytes
                val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "application/octet-stream"
                    putExtra(Intent.EXTRA_TITLE, name)
                }
                startActivityForResult(intent, requestSave)
            }
            "openFile" -> {
                if (dialogOpen()) {
                    result.error("busy", "another dialog is open", null)
                    return
                }
                pendingOpen = result
                val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = "*/*"
                }
                startActivityForResult(intent, requestOpen)
            }
            else -> result.notImplemented()
        }
    }

    private fun handleSecurity(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "isDeviceSecure" -> result.success(keyguard().isDeviceSecure)
            "confirmDeviceCredential" -> {
                if (dialogOpen()) {
                    result.error("busy", "another dialog is open", null)
                    return
                }
                val km = keyguard()
                if (!km.isDeviceSecure) {
                    result.success("unavailable")
                    return
                }
                val title = call.argument<String>("title") ?: "Confirm it's you"
                val body = call.argument<String>("body")
                    ?: "Enter your device PIN, pattern, or password"
                @Suppress("DEPRECATION")
                val intent = km.createConfirmDeviceCredentialIntent(title, body)
                if (intent == null) {
                    result.success("unavailable")
                    return
                }
                pendingCredential = result
                startActivityForResult(intent, requestCredential)
            }
            "setSecure" -> {
                val on = call.argument<Boolean>("on") ?: false
                if (on) {
                    window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                } else {
                    window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
                }
                result.success(null)
            }
            else -> result.notImplemented()
        }
    }

    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        val uri: Uri? = if (resultCode == Activity.RESULT_OK) data?.data else null

        when (requestCode) {
            requestSave -> {
                val result = pendingSave
                val bytes = pendingBytes
                pendingSave = null
                pendingBytes = null
                if (result == null) return
                if (uri == null || bytes == null) {
                    result.success(false)
                    return
                }
                try {
                    val stream = contentResolver.openOutputStream(uri, "wt")
                    if (stream == null) {
                        result.success(false)
                    } else {
                        stream.use { it.write(bytes) }
                        result.success(true)
                    }
                } catch (e: Exception) {
                    result.error("write_failed", "could not write the backup file", null)
                }
            }
            requestOpen -> {
                val result = pendingOpen
                pendingOpen = null
                if (result == null) return
                if (uri == null) {
                    result.success(null)
                    return
                }
                try {
                    val stream = contentResolver.openInputStream(uri)
                    if (stream == null) {
                        result.success(null)
                    } else {
                        stream.use { s ->
                            val out = ByteArrayOutputStream()
                            val chunk = ByteArray(8192)
                            while (out.size() <= maxBytes) {
                                val n = s.read(chunk)
                                if (n < 0) break
                                out.write(chunk, 0, n)
                            }
                            if (out.size() > maxBytes) {
                                result.error("too_large", "that file is too large to be a backup", null)
                            } else {
                                result.success(out.toByteArray())
                            }
                        }
                    }
                } catch (e: Exception) {
                    result.error("read_failed", "could not read the file", null)
                }
            }
            requestCredential -> {
                val result = pendingCredential
                pendingCredential = null
                // Distinguish the outcomes so Dart can tell a user cancel from
                // the prompt failing to appear (see DeviceAuthResult).
                val outcome = when (resultCode) {
                    Activity.RESULT_OK -> "ok"
                    Activity.RESULT_CANCELED -> "cancelled"
                    else -> "error"
                }
                result?.success(outcome)
            }
        }
    }
}