import java.time.Instant
import java.time.temporal.ChronoUnit
import java.util.Properties

plugins {
    id("com.android.application")
    id("com.android.legacy-kapt")
}

val tv = rootProject.file("../android-tv")
val branding = rootProject.file("../branding")
val generated = layout.buildDirectory.dir("generated/trillTv")
val tvArt = generated.map { it.dir("art") }
val presets = generated.map { it.dir("presets") }
val presetSource = providers.gradleProperty("trillPresets").orNull?.let { file(it) } ?: tv.resolve("presets")
val nativeLibs = layout.buildDirectory.dir("generated/native")
val symbols = layout.buildDirectory.dir("generated/symbols")
val notices = layout.buildDirectory.dir("generated/notices")
val abis = listOf("armeabi-v7a", "arm64-v8a")
// Written by packaging/version.py. F-Droid reads the same file.
val appVersion = Properties().apply { rootProject.file("version.properties").inputStream().use { load(it) } }

android {
    namespace = "com.trillplayer.android"
    compileSdk = 37

    defaultConfig {
        applicationId = "com.trillplayer.android"
        ndk.abiFilters.addAll(abis)
        manifestPlaceholders["trillLabel"] = "Trill"
        minSdk = 28
        targetSdk = 36
        versionCode = appVersion.getProperty("versionCode").toInt()
        versionName = appVersion.getProperty("versionName")
    }

    // One app ID and signing key, so either version can update the other.
    // play has Google Cast. foss leaves out that proprietary library.
    flavorDimensions += "store"
    productFlavors {
        create("play") { isDefault = true }
        create("foss")
    }
    // Google encrypts this block, so F-Droid refuses APKs that contain it.
    dependenciesInfo.includeInApk = false

    // Generated directories go in as plain files (AGP 9 refuses providers
    // here); preBuild depends on the tasks that fill them.
    sourceSets.getByName("main").apply {
        kotlin.srcDir(tv.resolve("app/src/main/java"))
        res.srcDirs(tv.resolve("app/src/main/res"), tvArt.get().asFile)
        assets.srcDirs(presets.get().asFile, notices.get().asFile)
        // Ignore stale binaries in the original source tree.
        jniLibs.setSrcDirs(listOf(nativeLibs.get().asFile))
    }
    for (store in listOf("play", "foss")) {
        sourceSets.getByName(store).kotlin.srcDir(tv.resolve("app/src/$store/java"))
    }
    packaging {
        // Our scripts strip these. Gradle would strip them again only on machines
        // that have its preferred NDK, and the APKs would differ.
        jniLibs.keepDebugSymbols.add("**/*.so")
    }

    buildTypes {
        getByName("release") {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    buildFeatures {
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    jvmToolchain(21)
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
}

dependencies {
    implementation("androidx.activity:activity:1.13.0")
    "playImplementation"("com.google.android.gms:play-services-cast-tv:21.1.1")
    "playImplementation"("com.google.android.gms:play-services-cast:23.0.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.11.1")
    implementation("androidx.webkit:webkit:1.18.0")
    implementation("androidx.media3:media3-exoplayer:1.11.1")
    implementation("androidx.media3:media3-session:1.11.1")
    implementation("androidx.room:room-runtime:2.8.5")
    implementation("androidx.work:work-runtime-ktx:2.12.0")
    implementation("com.squareup.okhttp3:okhttp:5.5.1")
    // Cast asks for Fragment 1.1, which is too old for activity results.
    constraints { "playImplementation"("androidx.fragment:fragment:1.8.9") }
    constraints { implementation("com.google.guava:guava:33.8.0-android") { because("CVE-2026-102554") } }
    kapt("androidx.room:room-compiler:2.8.5")
    // Room 2.8's compiler reads Kotlin metadata only up to 2.3 on its own.
    kapt("org.jetbrains.kotlin:kotlin-metadata-jvm:2.5.0")
}

val webAssets = layout.buildDirectory.dir("generated/trillWeb")
val syncWeb by tasks.registering(Sync::class) {
    into(webAssets)
    from(rootProject.file("../web")) {
        include("index.html", "app.js", "app.css", "random-grid.js")
        eachFile { if (name != "index.html") path = "ui/$name" }
        filesMatching("index.html") {
            filter { line: String ->
                when (line) {
                    "</head>" -> """<link rel="stylesheet" href="/ui/android.css">""" + "\n" + line
                    """<script src="/ui/app.js"></script>""" -> """<script src="/ui/android.js"></script>""" + "\n" + line
                    else -> line
                }
            }
        }
    }
    from(rootProject.file("../branding/fonts")) { into("ui") }
    for (theme in listOf("light", "dark")) {
        from(rootProject.file("../branding/$theme")) {
            into("ui")
            include("icon-64-transparent.png")
            rename("icon-64-transparent.png", "trill-bird-$theme.png")
        }
    }
    from(rootProject.file("../branding/svg")) {
        into("ui")
        include("trill-bird-light.svg", "trill-bird-dark.svg", "trill-icon.svg", "trill-nothing-playing.svg",
            "trill-logo-horizontal-light.svg", "trill-logo-horizontal-dark.svg")
    }
}
// Launcher icon, from the branding masters.
val iconRes = layout.buildDirectory.dir("generated/trillIcon")
val syncIcon by tasks.registering(Sync::class) {
    into(iconRes)
    from(rootProject.file("../branding/light")) {
        include("app-icon-512.png", "app-icon-192.png")
        eachFile {
            path = if (name == "app-icon-512.png") "drawable-nodpi/trill_icon_round.png" else "mipmap-xxxhdpi/trill_icon.png"
        }
    }
    includeEmptyDirs = false
}
android.sourceSets.getByName("main").res.srcDir(iconRes.get().asFile)
tasks.matching { it.name == "preBuild" }.configureEach { dependsOn(syncIcon) }
android.sourceSets.getByName("main").assets.srcDir(webAssets.get().asFile)
tasks.matching { it.name == "preBuild" }.configureEach { dependsOn(syncWeb) }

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
val buildNative = abis.map { abi ->
    tasks.register<Exec>("buildPlayer_" + abi) {
        val script = rootProject.file("scripts/build-rust-player.sh")
        val dest = nativeLibs.map { it.file("$abi/libtrill_rust_player.so") }
        val symbolDir = symbols.map { it.dir(abi) }
        commandLine(script, abi, dest.get().asFile)
        environment("TRILL_SYMBOLS", symbolDir.get().asFile.path)
        inputs.file(script)
        for (dir in listOf("rust-player","../slimproto-player")) {
            inputs.files(rootProject.fileTree(dir) { include("Cargo.*", "rust-toolchain.toml", "src/**", "jni.c") })
        }
        inputs.property("ndk", providers.environmentVariable("ANDROID_NDK_HOME").orElse(""))
        outputs.files(dest, symbolDir.map { it.file("libtrill_rust_player.so.sym") })
    }
}
// projectM's generator writes into its source directory. Build ABIs serially.
val buildMilkdrop by tasks.registering {
    val script = tv.resolve("scripts/build-milkdrop.sh")
    inputs.files(script, tv.resolve("milkdrop/milkdrop.c"), tv.resolve("milkdrop/projectm-beat-sensitivity.patch"))
    inputs.property("ndk", providers.environmentVariable("ANDROID_NDK_HOME").orElse(""))
    for (abi in abis) {
        outputs.files(listOf("libprojectM-4.so", "libtrill_milkdrop.so").map { nativeLibs.get().file("$abi/$it") })
        outputs.files(listOf("libprojectM-4.so", "libtrill_milkdrop.so").map { symbols.get().file("$abi/$it.sym") })
    }
    doLast {
        for (abi in abis) {
            providers.exec {
                commandLine(script, nativeLibs.get().dir(abi).asFile, abi)
                environment("TRILL_SYMBOLS", symbols.get().dir(abi).asFile.path)
            }.result.get().assertNormalExitValue()
        }
    }
}

val buildNotices by tasks.registering(Exec::class) {
    dependsOn(buildMilkdrop, buildNative)
    commandLine(rootProject.file("scripts/notices.sh"), notices.get().asFile)
    outputs.dir(notices)
    outputs.upToDateWhen { false }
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
tasks.named("preBuild") { dependsOn(syncTvArt, buildNative, buildMilkdrop, syncPresets, buildNotices) }

// Per-build details: when it was built, and the selected runtime versions
// (including transitive dependencies) alongside the licence and notice files
// retained by the Android packager. Release builds use the commit's time, so
// that anyone can rebuild the same APK.
abstract class BuildDetails : DefaultTask() {
    @get:Input abstract val stamp: Property<String>
    @get:Input abstract val libraries: ListProperty<String>
    @get:OutputDirectory abstract val output: DirectoryProperty

    @TaskAction
    fun write() {
        val out = output.get().asFile
        out.resolve("licenses").mkdirs()
        out.resolve("trill-build-time.txt").writeText(stamp.get())
        out.resolve("licenses/android-libraries.txt").writeText(libraries.get().joinToString("\n", postfix = "\n"))
    }
}
val commitTime = providers.exec { commandLine("git", "-C", rootDir.path, "log", "-1", "--format=%ct") }.standardOutput.asText
androidComponents.onVariants { variant ->
    // Only the Play bundle carries the symbol tables. APKs don't change.
    if (variant.flavorName == "play" && variant.buildType == "release") {
        for (abi in abis) {
            for (lib in listOf("libtrill_rust_player.so", "libprojectM-4.so", "libtrill_milkdrop.so")) {
                variant.bundleConfig.addMetadataFile(
                    "com.android.tools.build.debugsymbols/$abi",
                    objects.fileProperty().fileProvider(symbols.map { it.file("$abi/$lib.sym").asFile }),
                )
            }
        }
    }
    val details = tasks.register<BuildDetails>("${variant.name}BuildDetails") {
        stamp.set(
            if (variant.buildType == "release") commitTime.map { Instant.ofEpochSecond(it.trim().toLong()).toString() }
            else provider { Instant.now().truncatedTo(ChronoUnit.SECONDS).toString() },
        )
        libraries.set(provider {
            variant.runtimeConfiguration.incoming.resolutionResult.allComponents
                .mapNotNull { it.moduleVersion?.toString() }.distinct().sorted()
        })
    }
    variant.sources.assets?.addGeneratedSourceDirectory(details, BuildDetails::output)
}
// Startup profiles can differ between machines, which would stop F-Droid
// matching its build to ours.
tasks.configureEach { if (name.contains("ArtProfile")) enabled = false }
