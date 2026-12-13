package com.drafftink.netdisk.android

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import androidx.lifecycle.viewmodel.compose.viewModel
import java.io.File

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            MaterialTheme {
                Surface(modifier = Modifier.fillMaxSize()) {
                    NetdiskScreen(this)
                }
            }
        }
    }
}

@Composable
fun NetdiskScreen(activity: MainActivity, vm: DriveViewModel = viewModel()) {
    val progress by vm.progress.collectAsState()
    val pickLauncher = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri == null) return@rememberLauncherForActivityResult
        val name = activity.displayName(uri)
        val cacheFile = File(activity.cacheDir, name)
        activity.contentResolver.openInputStream(uri)?.use { input ->
            cacheFile.outputStream().use { output -> input.copyTo(output) }
        }
        vm.importAndUpload(cacheFile.absolutePath, name)
    }

    Scaffold { padding ->
        Column(modifier = Modifier.padding(padding).padding(16.dp)) {
            OutlinedTextField(
                value = vm.baseUrl.value,
                onValueChange = { vm.baseUrl.value = it },
                label = { Text("服务地址") },
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = vm.token.value,
                onValueChange = { vm.token.value = it },
                label = { Text("访问 token") },
                visualTransformation = PasswordVisualTransformation(),
                modifier = Modifier.fillMaxWidth(),
            )
            Row {
                Button(onClick = { vm.configure() }) { Text("连接") }
                Button(onClick = { vm.refresh() }) { Text("刷新") }
                Button(onClick = { vm.replay() }) { Text("重放离线") }
                Button(onClick = { pickLauncher.launch(arrayOf("*/*")) }) { Text("选择并上传") }
            }
            Text(vm.message.value)
            Text("进度事件：${progress.size}")
            LazyColumn {
                items(vm.nodes, key = { it.id }) { node ->
                    Row(modifier = Modifier.fillMaxWidth().padding(vertical = 6.dp)) {
                        Text(
                            text = "${if (node.kind == "dir") "目录" else "文件"} ${node.name} · ${node.sizeBytes} B",
                            modifier = Modifier.weight(1f),
                        )
                        node.fileId?.let { fileId ->
                            Button(onClick = { vm.download(fileId, node.name) }) { Text("下载") }
                            Button(onClick = {
                                val file = File(vm.downloadsDir(), node.name)
                                if (file.exists()) {
                                    val uri = FileProvider.getUriForFile(
                                        activity,
                                        "${activity.packageName}.fileprovider",
                                        file,
                                    )
                                    activity.startActivity(
                                        Intent(Intent.ACTION_VIEW).apply {
                                            setDataAndType(uri, node.mime)
                                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                                        },
                                    )
                                } else {
                                    vm.message.value = "文件尚未下载：${node.name}"
                                }
                            }) { Text("打开") }
                        }
                    }
                }
            }
        }
    }
}

private fun Context.displayName(uri: Uri): String {
    val cursor = contentResolver.query(uri, null, null, null, null) ?: return "upload.bin"
    return cursor.use {
        val index = it.getColumnIndex(OpenableColumns.DISPLAY_NAME)
        if (index >= 0 && it.moveToFirst()) it.getString(index) else "upload.bin"
    }
}
