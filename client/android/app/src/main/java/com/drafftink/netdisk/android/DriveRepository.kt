package com.drafftink.netdisk.android

import android.content.Context
import android.content.SharedPreferences
import androidx.security.crypto.EncryptedSharedPreferences
import androidx.security.crypto.MasterKey
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.withContext
import uniffi.drive_android_uniffi.AndroidDrive
import uniffi.drive_android_uniffi.FfiException
import uniffi.drive_android_uniffi.FfiFileRef
import uniffi.drive_android_uniffi.FfiNode
import uniffi.drive_android_uniffi.FfiPaths
import uniffi.drive_android_uniffi.FfiProgress
import uniffi.drive_android_uniffi.ProgressReporter
import uniffi.drive_android_uniffi.TokenSource
import java.util.UUID

class DriveRepository(context: Context) {
    private val app = context.applicationContext
    private val prefs: SharedPreferences = run {
        val masterKey = MasterKey.Builder(app).setKeyScheme(MasterKey.KeyScheme.AES256_GCM).build()
        EncryptedSharedPreferences.create(
            app,
            "netdisk_secure",
            masterKey,
            EncryptedSharedPreferences.PrefKeyEncryptionScheme.AES256_SIV,
            EncryptedSharedPreferences.PrefValueEncryptionScheme.AES256_GCM,
        )
    }

    private val tokenSource = object : TokenSource {
        override fun token(): String? = prefs.getString(KEY_TOKEN, null)
    }

    private val reporter = object : ProgressReporter {
        override fun onProgress(event: FfiProgress) {
            _progress.value = (_progress.value + event).takeLast(50)
        }
    }

    private val _progress = MutableStateFlow<List<FfiProgress>>(emptyList())
    val progress: StateFlow<List<FfiProgress>> = _progress

    private var drive: AndroidDrive? = null

    fun isConfigured(): Boolean = drive != null

    fun savedBaseUrl(): String = prefs.getString(KEY_BASE_URL, DEFAULT_BASE_URL) ?: DEFAULT_BASE_URL

    fun configure(baseUrl: String, token: String): Result<Unit> = runCatching {
        prefs.edit()
            .putString(KEY_BASE_URL, baseUrl)
            .putString(KEY_TOKEN, token)
            .apply()
        drive = AndroidDrive(app.filesDir.absolutePath, baseUrl, tokenSource, reporter)
    }

    fun paths(): FfiPaths = requireDrive().paths()

    fun downloadsDir(): String = paths().downloads

    suspend fun listNodes(): Result<List<FfiNode>> = runCatching {
        requireDrive().listNodes(false)
    }

    suspend fun importFile(sourceAbs: String, displayName: String): Result<String> = withContext(Dispatchers.IO) {
        runCatching { requireDrive().importFile(sourceAbs, displayName) }
    }

    suspend fun upload(relativePath: String, sensitivity: String = "l1"): Result<FfiFileRef> {
        val taskId = UUID.randomUUID().toString()
        val drive = requireDrive()
        return runCatching {
            drive.upload(taskId, relativePath, sensitivity, null)
        }.also {
            drive.cancel(taskId)
        }
    }

    fun cancel(taskId: String) {
        drive?.cancel(taskId)
    }

    suspend fun download(fileId: String, relativeTarget: String): Result<Unit> = runCatching {
        requireDrive().download(fileId, relativeTarget, null, null)
    }

    suspend fun replayPending(): Result<ULong> = runCatching {
        requireDrive().replayPending()
    }

    private fun requireDrive(): AndroidDrive =
        drive ?: throw FfiException.Drive("E_DRIVE_UNAUTHORIZED", "请先在设置页连接服务")

    private companion object {
        const val KEY_BASE_URL = "base_url"
        const val KEY_TOKEN = "token"
        const val DEFAULT_BASE_URL = "http://10.0.2.2:8080"
    }
}
