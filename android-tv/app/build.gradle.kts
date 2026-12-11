import java.time.Instant
import java.time.temporal.ChronoUnit

plugins {
    id("com.android.application") version "8.13.0"
    id("org.jetbrains.kotlin.android") version "2.2.21"
}

val mobile = rootProject.file("../android")
val branding = rootProject.file("../branding")
val generated = layout.buildDirectory.dir("generated/trillTv")
val sharedCode = generated.map { it.dir("shared") }
val tvArt = generated.map { it.dir("art") }
val fonts = generated.map { it.dir("assets") }
val buildInfo = generated.map { it.dir("buildInfo") }
val buildStamp = buildInfo.map { it.file("trill-build-time.txt") }
val tvJniDir = generated.map { it.dir("jniLibs") }
val engine = tvJniDir.map { it.file("armeabi-v7a/libtrill_rust_player.so") }
val milkdropLibs = generated.map { it.dir("milkdropJni") }
val presets = generated.map { it.dir("presets") }
val presetSource = rootProject.file(".tooling/presets")

android {
    // Match the shared JNI bindings and TrillConnection's BuildConfig.
    namespace = "com.trillplayer.android"
    compileSdk = 36
    defaultConfig {
        applicationId = "com.trillplayer.tv"
        minSdk = 28
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        ndk.abiFilters.add("armeabi-v7a")
    }
    buildFeatures.buildConfig = true
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    sourceSets.getByName("main").apply {
        res.srcDir(tvArt)
        assets.srcDir(fonts)
        assets.srcDir(buildInfo)
        jniLibs.srcDir(tvJniDir)
        jniLibs.srcDir(milkdropLibs)
        assets.srcDir(presets)
    }
    packaging.jniLibs.keepDebugSymbols.add("**/libtrill_rust_player.so")
}

kotlin {
    jvmToolchain(21)
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
    sourceSets.getByName("main").kotlin.srcDir(sharedCode)
}

dependencies {
    implementation("androidx.activity:activity:1.11.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.9.4")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    constraints {
        implementation("androidx.collection:collection:1.5.0")
        implementation("androidx.annotation:annotation-experimental:1.5.0")
        implementation("androidx.tracing:tracing:1.2.0")
    }
}

val syncPhoneCode by tasks.registering(Sync::class) {
    into(sharedCode)
    from(mobile.resolve("app/src/main/java")) { include("**/TrillConnection.kt", "**/RustLibrary.kt", "**/RemoteTunnel.kt") }
}
val syncTvArt by tasks.registering(Sync::class) {
    into(tvArt)
    from(rootProject.file("../web/icons/tours.png")) {
        rename { "trill_tv_tours.png" }
        into("drawable-nodpi")
    }
    from(branding.resolve("dark")) {
        include("logo-horizontal-transparent.png", "icon-512-transparent.png", "icon-256-transparent.png", "app-icon-256.png")
        rename("logo-horizontal-transparent.png", "trill_tv_logo.png")
        rename("app-icon-256.png", "trill_tv_icon.png")
        rename("icon-512-transparent.png", "trill_tv_wordmark_bird.png")
        rename("icon-256-transparent.png", "trill_tv_wren.png")
        into("drawable-nodpi")
    }
}
val syncFonts by tasks.registering(Sync::class) {
    from(branding.resolve("fonts"))
    into(fonts)
}
val writeBuildStamp by tasks.registering {
    outputs.file(buildStamp)
    outputs.upToDateWhen { false }
    doLast {
        val stamp = buildStamp.get().asFile
        stamp.parentFile.mkdirs()
        stamp.writeText(Instant.now().truncatedTo(ChronoUnit.SECONDS).toString())
    }
}
val buildTvPlayer by tasks.registering(Exec::class) {
    val script = mobile.resolve("scripts/build-rust-player.sh")
    commandLine(script, "armeabi-v7a", engine.get().asFile)
    inputs.file(script)
    inputs.files(fileTree(mobile.resolve("rust-player")) { include("Cargo.*", "src/**", "jni.c") })
    inputs.files(fileTree(rootProject.file("../slimproto-player")) {
        include("Cargo.*", "src/**")
        exclude("src/bin/**")
    })
    inputs.property("androidNdkHome", providers.environmentVariable("ANDROID_NDK_HOME").orElse(""))
    outputs.file(engine)
}
// projectM (MilkDrop, LGPL-2.1) and Trill's JNI wrapper, as separate shared libraries.
val buildMilkdrop by tasks.registering(Exec::class) {
    val script = rootProject.file("scripts/build-milkdrop.sh")
    val out = milkdropLibs.map { it.dir("armeabi-v7a") }
    commandLine(script, out.get().asFile)
    inputs.file(script)
    inputs.file(rootProject.file("milkdrop/milkdrop.c"))
    inputs.file(rootProject.file("milkdrop/projectm-beat-sensitivity.patch"))
    inputs.property("androidNdkHome", providers.environmentVariable("ANDROID_NDK_HOME").orElse(""))
    outputs.dir(milkdropLibs)
}

// MilkDrop presets as numbered assets plus an index of their names: the asset
// packer skips some file names, such as folders starting with "_". The
// "! Transition" presets only fade to black, so they're left out, and so are
// presets that draw custom shapes hundreds of times a frame: projectM runs
// each instance's code on the CPU, and on the TV those manage 5-14 fps. The
// app also skips and remembers any other preset that turns out to be slow.
val maxShapeInstances = 300
fun shapeInstances(preset: String): Int {
    val enabled = Regex("""^shapecode_(\d+)_enabled=1""", RegexOption.MULTILINE).findAll(preset).map { it.groupValues[1] }.toSet()
    return Regex("""^shapecode_(\d+)_num_inst=(\d+)""", RegexOption.MULTILINE).findAll(preset)
        .filter { it.groupValues[1] in enabled }.sumOf { it.groupValues[2].toInt() }
}
val syncPresets by tasks.registering {
    val milks = fileTree(presetSource) {
        include("**/*.milk")
        exclude("! Transition/**", ".git/**")
    }
    inputs.files(milks)
    outputs.dir(presets)
    doLast {
        val out = presets.get().asFile.resolve("milkdrop")
        out.deleteRecursively()
        out.mkdirs()
        val files = milks.files.sortedBy { it.relativeTo(presetSource).invariantSeparatorsPath }
            .filter { shapeInstances(it.readText()) <= maxShapeInstances }
        check(files.isNotEmpty()) { "MilkDrop presets required at $presetSource (see README.md)" }
        files.forEachIndexed { index, file -> file.copyTo(out.resolve("$index.milk")) }
        out.resolve("index.txt").writeText(files.joinToString("\n", postfix = "\n") {
            it.relativeTo(presetSource).invariantSeparatorsPath.removeSuffix(".milk")
        })
    }
}
tasks.named("preBuild") { dependsOn(syncPhoneCode, syncTvArt, syncFonts, writeBuildStamp, buildTvPlayer, buildMilkdrop, syncPresets) }
