package com.drafftink.netdisk.android

import android.app.Application
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.launch
import uniffi.drive_android_uniffi.FfiNode

class DriveViewModel(app: Application) : AndroidViewModel(app) {
    private val repo = DriveRepository(app)

    val baseUrl = mutableStateOf(repo.savedBaseUrl())
    val token = mutableStateOf("")
    val configured = mutableStateOf(repo.isConfigured())
    val message = mutableStateOf("")
    val nodes = mutableStateListOf<FfiNode>()
    val progress = repo.progress

    fun downloadsDir(): String = repo.downloadsDir()

    fun configure() {
        repo.configure(baseUrl.value, token.value)
            .onSuccess {
                configured.value = true
                token.value = ""
                message.value = "已连接校内服务，token 只保存在 Android Keystore 与 Rust 层"
                refresh()
            }
            .onFailure { message.value = "连接失败：${it.message}" }
    }

    fun refresh() {
        viewModelScope.launch {
            repo.listNodes()
                .onSuccess { list ->
                    nodes.clear()
                    nodes.addAll(list)
                }
                .onFailure { message.value = "列表失败：${it.message}" }
        }
    }

    fun importAndUpload(cachePath: String, displayName: String) {
        viewModelScope.launch {
            repo.importFile(cachePath, displayName)
                .onSuccess { relative ->
                    message.value = "已导入 uploads/$relative，开始上传"
                    repo.upload(relative)
                        .onSuccess { message.value = "上传完成：${it.fileId}" }
                        .onFailure { message.value = "上传失败：${it.message}" }
                    refresh()
                }
                .onFailure { message.value = "导入失败：${it.message}" }
        }
    }

    fun download(fileId: String, relativeTarget: String) {
        viewModelScope.launch {
            repo.download(fileId, relativeTarget)
                .onSuccess { message.value = "已下载到 downloads/$relativeTarget" }
                .onFailure { message.value = "下载失败：${it.message}" }
        }
    }

    fun replay() {
        viewModelScope.launch {
            repo.replayPending()
                .onSuccess { message.value = "已重放 $it 条离线操作" }
                .onFailure { message.value = "重放失败：${it.message}" }
            refresh()
        }
    }
}
