plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.kapt")
}

val rustPlayer = providers.gradleProperty("trillRustPlayer").map { it.toBooleanStrict() }.orElse(true).get()
val legacyPhone = providers.gradleProperty("trillLegacyPhone").map { it.toBooleanStrict() }.orElse(false).get()
val engineLibrary = if (rustPlayer) "libtrill_rust_player.so" else "libsqueezelite.so"
val otherEngineLibrary = if (rustPlayer) "libsqueezelite.so" else "libtrill_rust_player.so"
val engineFile = layout.projectDirectory.file("src/main/jniLibs/arm64-v8a/$engineLibrary")

android {
    namespace = "com.trillplayer.android"
    compileSdk = 36

    defaultConfig {
        applicationId = if (legacyPhone) "uk.co.trill.android" else "com.trillplayer.android"
        ndk.abiFilters.add("arm64-v8a")
        manifestPlaceholders["trillLabel"] = "Trill"
        manifestPlaceholders["launcherActivity"] = if (legacyPhone) "uk.co.trill.android.MainActivity" else "com.trillplayer.android.Launcher"
        buildConfigField("boolean", "RUST_PLAYER", rustPlayer.toString())
        minSdk = 28
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
    }

    packaging {
        jniLibs.keepDebugSymbols.add("**/$engineLibrary")
        jniLibs.excludes.add("**/$otherEngineLibrary")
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
    implementation("androidx.activity:activity:1.11.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.9.4")
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.media3:media3-exoplayer:1.8.0")
    implementation("androidx.media3:media3-session:1.8.0")
    implementation("androidx.room:room-runtime:2.8.3")
    implementation("androidx.work:work-runtime-ktx:2.11.0")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
    kapt("androidx.room:room-compiler:2.8.3")
}

val webAssets = layout.buildDirectory.dir("generated/trillWeb")
val syncWeb by tasks.registering(Sync::class) {
    into(webAssets)
    from(rootProject.file("../web")) {
        include("index.html", "app.js", "app.css")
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
            include("icon-256-transparent.png", "icon-64-transparent.png", "icon-32-transparent.png", "logo-horizontal-transparent.png")
            rename("icon-256-transparent.png", "trill-watermark-$theme.png")
            rename("icon-64-transparent.png", "trill-bird-$theme.png")
            rename("icon-32-transparent.png", "trill-icon-$theme.png")
            rename("logo-horizontal-transparent.png", "trill-logo-$theme.png")
        }
    }
}
android.sourceSets.getByName("main").assets.srcDir(webAssets)
tasks.matching { it.name == "preBuild" }.configureEach { dependsOn(syncWeb) }

if (rustPlayer) {
    val buildRustPlayer by tasks.registering(Exec::class) {
        val script = rootProject.file("scripts/build-rust-player.sh")
        commandLine(script)
        inputs.file(script)
        inputs.files(rootProject.fileTree("rust-player") {
            include("Cargo.toml", "Cargo.lock", "jni.c", "src/**")
        })
        inputs.files(rootProject.fileTree("../slimproto-player") {
            include("Cargo.toml", "Cargo.lock", "src/**")
            exclude("src/bin/**")
        })
        inputs.property("androidNdkHome", providers.environmentVariable("ANDROID_NDK_HOME").orElse(""))
        outputs.file(engineFile)
    }
    tasks.matching { it.name == "preBuild" }.configureEach {
        dependsOn(buildRustPlayer)
    }
} else {
    tasks.matching { it.name == "preBuild" }.configureEach {
        doFirst {
            check(engineFile.asFile.isFile) {
                "Run android/scripts/build-squeezelite.sh before packaging the Squeezelite build."
            }
        }
    }
}
