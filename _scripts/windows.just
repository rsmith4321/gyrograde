import 'common.just'

NameSuffix := if Arch == "aarch64" { "windows-arm64" } else { "windows64" }
export CLANG_PATH := LLVMPath / "clang.exe"

# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~ Dependencies ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

[no-cd]
install-deps:
    #!powershell
    $ProgressPreference = 'SilentlyContinue'
    $ErrorActionPreference = 'Stop'
    if ("{{Arch}}" -eq "aarch64") {
        rustup target add aarch64-pc-windows-msvc
    }

    mkdir "{{ExtDir}}" -ErrorAction SilentlyContinue
    cd "{{ExtDir}}"

    $Python = "python";
    if (Get-Command "python3.10.exe" -ErrorAction SilentlyContinue) {
        $Python = "python3.10";
    } elseif (Get-Command "python3.exe" -ErrorAction SilentlyContinue) {
        $Python = "python3";
    } elseif (Get-Command "python.exe" -ErrorAction SilentlyContinue) {
        $Python = "python";
    } else {
        if (-not (Test-Path -Path "{{ExtDir}}/WPy64-310100b3")) {
            echo "Downloading WinPython"
            wget https://github.com/winpython/winpython/releases/download/6.1.20230227/Winpython64-3.10.10.0dotb3.exe -O "winpython.exe"
            7z x -y winpython.exe
            del winpython.exe
        }
        $Python = resolve-path "{{ExtDir}}\WPy64-310100b3\python-3.10.10.amd64\python.exe"
    }

    # ――――――――――――――――――――――――――――――――――――――――― Qt ――――――――――――――――――――――――――――――――――――――――――
    if (-not (Test-Path -Path "{{QtVersion}}/{{QtArch}}")) {
        echo "Downloading Qt {{QtVersion}}"
        & $Python -m pip install -U pip aqtinstall===3.2.0
        if (-not (Test-Path -Path "{{QtVersion}}/msvc2019_64")) {
            & $Python -m aqt install-qt windows desktop {{QtVersion}} win64_msvc2019_64 -m qtshadertools
        }
        if ("{{QtArch}}" -eq "msvc2019_arm64") {
            & $Python -m aqt install-qt windows desktop {{QtVersion}} win64_{{QtArch}}
        }
    }
    # ――――――――――――――――――――――――――――――――――――――――― Qt ――――――――――――――――――――――――――――――――――――――――――

    # ――――――――――――――――――――――――――――――――――――――― FFmpeg ――――――――――――――――――――――――――――――――――――――――
    if (-not (Test-Path -Path "{{FFmpeg}}")) {
        echo "Downloading {{FFmpeg}}"
        # The draft release is private: this needs the GitHub CLI signed in with access to the repository.
        if (-not (Get-Command "gh.exe" -ErrorAction SilentlyContinue)) { throw "The GitHub CLI (gh) is required to download the slim FFmpeg bundle." }
        gh release download "{{WindowsFFmpegRelease}}" --repo "{{WindowsFFmpegRepo}}" --pattern "{{FFmpeg}}.zip" --clobber
        if ($LASTEXITCODE -ne 0) { throw "Downloading {{FFmpeg}}.zip from {{WindowsFFmpegRepo}} failed." }
        if ((Get-FileHash -LiteralPath "{{FFmpeg}}.zip" -Algorithm SHA256).Hash.ToLowerInvariant() -ne "{{WindowsFFmpegSHA256}}") {
            throw "FFmpeg archive SHA-256 mismatch; refusing to extract it."
        }
        Expand-Archive -LiteralPath "{{FFmpeg}}.zip" -DestinationPath .
        Remove-Item -LiteralPath "{{FFmpeg}}.zip"
    }
    & $Python "{{ProjectDir}}/tests/export-lut/check_windows_ffmpeg.py" "{{FFMPEG_DIR}}" --target-arch "{{FFMPEG_ARCH}}" --app-coverage
    if ($LASTEXITCODE -ne 0) { throw "FFmpeg bundle does not support the required export filters/codecs." }
    # ――――――――――――――――――――――――――――――――――――――― FFmpeg ――――――――――――――――――――――――――――――――――――――――

    # ――――――――――――――――――――――――――――――――――――――― OpenCV ――――――――――――――――――――――――――――――――――――――――
    if (-not (Test-Path -Path "vcpkg/installed/{{VcpkgArch}}/lib/opencv_core4.lib")) {
        echo "Downloading OpenCV"
        if (-not (Test-Path -LiteralPath "vcpkg/.vcpkg-root")) {
            git clone --depth 1 https://github.com/Microsoft/vcpkg.git vcpkg
            if ($LASTEXITCODE -ne 0) { throw "vcpkg clone failed" }
        }
        .\vcpkg\bootstrap-vcpkg.bat -disableMetrics
        #Add-Content .\vcpkg\triplets\arm64-windows.cmake -Value  "`nset(VCPKG_CMAKE_SYSTEM_VERSION 10.0.22621.0)"
        #Add-Content .\vcpkg\triplets\arm64-windows.cmake -Value  "`nset(CMAKE_SYSTEM_VERSION 10.0.22621.0)"
        #Remove-Item -Path "C:\Program Files (x86)\Windows Kits\10\Include\10.0.26100.0" -Recurse -Force
        #Remove-Item -Path "C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0" -Recurse -Force
        #Remove-Item -Path "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0" -Recurse -Force
        .\vcpkg\vcpkg install "flatbuffers:{{VcpkgArch}}" --cmake-args=-DVCPKG_BUILD_TYPE=release
        .\vcpkg\vcpkg install "opencv4[core,calib3d,opencl,thread,intrinsics]:{{VcpkgArch}}" --cmake-args=-DVCPKG_BUILD_TYPE=release
        .\vcpkg\vcpkg install "opencl:{{VcpkgArch}}" --cmake-args=-DVCPKG_BUILD_TYPE=release
        # Keep the local vcpkg checkout and caches for incremental builds/retries.
    }
    # ――――――――――――――――――――――――――――――――――――――― OpenCV ――――――――――――――――――――――――――――――――――――――――

    # ――――――――――――――――――――――――――――――――――――――― LLVM ――――――――――――――――――――――――――――――――――――――――
    function Test-ClangKit([string]$Bin, [int]$MinimumMajor) {
        $Clang = Join-Path $Bin "clang.exe"
        if (!(Test-Path -LiteralPath $Clang -PathType Leaf) -or
            !(Test-Path -LiteralPath (Join-Path $Bin "libclang.dll") -PathType Leaf)) { return $false }
        try {
            $Version = (& $Clang --version) -join " "
            if ($LASTEXITCODE -ne 0 -or !($Version -match "clang version (\d+)") -or [int]$Matches[1] -lt $MinimumMajor) {
                return $false
            }
            $ResourceDir = (& $Clang -print-resource-dir) -join ""
            return ($LASTEXITCODE -eq 0 -and $ResourceDir -and
                (Test-Path -LiteralPath (Join-Path $ResourceDir "include/stddef.h") -PathType Leaf))
        } catch {
            return $false
        }
    }

    $DefaultBin = Join-Path "{{WindowsLLVMDir}}" "bin"
    if ([IO.Path]::GetFullPath("{{LLVMPath}}") -ne [IO.Path]::GetFullPath($DefaultBin)) {
        # Older VS toolsets can still use a matching LLVM 20 or 21 installation.
        $MinimumMajor = 22
        if ($env:VCToolsVersion -match "^14\.(\d+)\." -and [int]$Matches[1] -lt 52) { $MinimumMajor = 20 }
        if (!(Test-ClangKit "{{LLVMPath}}" $MinimumMajor)) {
            throw "LIBCLANG_PATH must be the bin directory of a working LLVM $MinimumMajor+ kit with matching clang.exe and libclang.dll."
        }
    } else {
        # libclang runs in the Rust build process, even when that process cross-compiles to ARM64.
        $RustHost = (& rustc -vV) -join " "
        if ($LASTEXITCODE -ne 0 -or !($RustHost -match "host: (x86_64|aarch64)-pc-windows-msvc")) {
            throw "Could not identify the x64 or ARM64 Windows Rust build host."
        }
        $LLVMHost = $Matches[1]
        $LLVMSHA256 = if ($LLVMHost -eq "aarch64") {
            "de718c58ebbc5f61d58c17b90457fcf42983bc2c4a4aba3e010d108713bfd7f1"
        } else {
            "d96c2cc1736f4eb7fa43cb9bbdf56d93551a9ae0a9aadb9c99c3c3b2b712a234"
        }
        $ReceiptPath = Join-Path "{{WindowsLLVMDir}}" "archive-sha256"
        $CachedHash = if (Test-Path -LiteralPath $ReceiptPath) { (Get-Content -LiteralPath $ReceiptPath -Raw).Trim() }
        if ($CachedHash -ne $LLVMSHA256 -or !(Test-ClangKit $DefaultBin 22)) {
            $LLVMPackage = "clang+llvm-{{WindowsLLVMVersion}}-$LLVMHost-pc-windows-msvc"
            $LLVMArchive = "$LLVMPackage.tar.xz"
            $Suffix = [Guid]::NewGuid().ToString("N")
            if (!(Test-Path -LiteralPath $LLVMArchive -PathType Leaf) -or
                (Get-FileHash -LiteralPath $LLVMArchive -Algorithm SHA256).Hash.ToLowerInvariant() -ne $LLVMSHA256) {
                $TempArchive = "$LLVMArchive.download-$Suffix"
                try {
                    Invoke-WebRequest -Uri "https://github.com/llvm/llvm-project/releases/download/llvmorg-{{WindowsLLVMVersion}}/$LLVMArchive" -OutFile $TempArchive
                    if ((Get-FileHash -LiteralPath $TempArchive -Algorithm SHA256).Hash.ToLowerInvariant() -ne $LLVMSHA256) {
                        throw "LLVM archive SHA-256 mismatch; refusing to extract it."
                    }
                    Move-Item -LiteralPath $TempArchive -Destination $LLVMArchive -Force
                } finally {
                    if (Test-Path -LiteralPath $TempArchive) { Remove-Item -LiteralPath $TempArchive -Force }
                }
            }
            $TempKit = "{{WindowsLLVMDir}}.incoming-$Suffix"
            $PreviousKit = "{{WindowsLLVMDir}}.previous-$Suffix"
            New-Item -ItemType Directory -Path $TempKit | Out-Null
            try {
                tar -xf $LLVMArchive -C $TempKit --strip-components 1 "$LLVMPackage/bin/clang.exe" "$LLVMPackage/bin/libclang.dll" "$LLVMPackage/lib/clang"
                if ($LASTEXITCODE -ne 0 -or !(Test-ClangKit (Join-Path $TempKit "bin") 22)) {
                    throw "LLVM portable kit could not be extracted or executed."
                }
                Set-Content -LiteralPath (Join-Path $TempKit "archive-sha256") -Value $LLVMSHA256
                if (Test-Path -LiteralPath "{{WindowsLLVMDir}}") {
                    Move-Item -LiteralPath "{{WindowsLLVMDir}}" -Destination $PreviousKit
                }
                Move-Item -LiteralPath $TempKit -Destination "{{WindowsLLVMDir}}"
            } catch {
                if ((Test-Path -LiteralPath $PreviousKit) -and !(Test-Path -LiteralPath "{{WindowsLLVMDir}}")) {
                    Move-Item -LiteralPath $PreviousKit -Destination "{{WindowsLLVMDir}}"
                }
                throw
            } finally {
                if (Test-Path -LiteralPath $TempKit) { Remove-Item -LiteralPath $TempKit -Recurse -Force }
            }
        }
    }
    # ――――――――――――――――――――――――――――――――――――――― LLVM ――――――――――――――――――――――――――――――――――――――――

# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~ Development ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

[no-cd]
build *param:
    cargo build --release -- {{param}}

[no-cd]
build-debug *param:
    $Env:OPENCV_LINK_LIBS="$Env:OPENCV_LINK_LIBS,opencv_ml4,opencv_videoio4" ; \
    cargo build -- {{param}}

[no-cd]
run *param:
    cargo run --release -- {{param}}

[no-cd]
test *param:
    cargo test -- {{param}}

[no-cd]
clippy:
    cargo clippy

[no-cd]
debug *param:
    $Env:OPENCV_LINK_LIBS="$Env:OPENCV_LINK_LIBS,opencv_ml4,opencv_videoio4" ; \
    cargo run -- {{param}}

[no-cd]
profile *param:
    cargo run --profile profile -- {{param}}

# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~ Deployment ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~
# ~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~~

[no-cd]
deploy features="" default_features="true":
    #!powershell
    $ErrorActionPreference = 'Stop'
    # Native exit codes do not trigger $ErrorActionPreference. This function
    # shadows xcopy so every copy below fails the recipe; optional copies call
    # xcopy.exe directly.
    function xcopy { $input | xcopy.exe @args; if ($LASTEXITCODE -ne 0) { throw "xcopy $args failed ($LASTEXITCODE)" } }

    $ProjectDir = resolve-path "{{ProjectDir}}"
    cd $ProjectDir
    # Never mix files from an earlier deploy or bundle into this runtime.
    if ((Test-Path "$ProjectDir\_deployment\_binaries\win64") -and (Get-ChildItem -Force "$ProjectDir\_deployment\_binaries\win64")) {
        throw "_deployment\_binaries\win64 is not empty; move or remove it before deploying"
    }
    $ReceiptPath = "$ProjectDir\_deployment\_binaries\win64-deploy.json"
    $ArchivePath = "$ProjectDir\_deployment\_binaries\Gyroflow-{{NameSuffix}}.zip"
    if ((Test-Path $ReceiptPath) -or (Test-Path $ArchivePath)) {
        throw "Move the previous deploy receipt and ZIP before deploying; outputs must be fresh"
    }
    mkdir "$ProjectDir\_deployment\_binaries\win64" -Force

    if ("{{Arch}}" -eq "aarch64") {
        $Target = "aarch64-pc-windows-msvc"
    } else {
        $Target = "x86_64-pc-windows-msvc"
    }

    $Commit = git rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw "Cannot read the source commit" }
    $Dirty = [bool](git status --porcelain)
    if ($LASTEXITCODE -ne 0) { throw "Cannot read the source status" }
    # default_features="false" omits Cargo defaults (crash-reporting), as the
    # reviewed Windows notices assume (docs/PLUS-DISTRIBUTION.md).
    if ("{{default_features}}" -notin @("true", "false")) { throw "default_features must be true or false" }
    $CargoArgs = @("build", "--locked", "--profile", "deploy", "--target", $Target)
    if ("{{default_features}}" -eq "false") { $CargoArgs += "--no-default-features" }
    if ("{{features}}") { $CargoArgs += @("--features", "{{features}}") }
    cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    $TargetDir   = resolve-path "{{ProjectDir}}\_deployment\_binaries\win64"
    $QtDir       = resolve-path "{{QtPath}}\.."
    $CargoTarget = resolve-path "{{ProjectDir}}\target\$Target\deploy"
    $FFmpegDir   = resolve-path "{{FFMPEG_DIR}}\bin"
    $OpenCVDir   = resolve-path "{{OpenCVPath}}\bin"

    $ffmpeg_files = Get-ChildItem "$FFmpegDir\*.dll"
    if (!$ffmpeg_files) {
        if ("{{Arch}}" -eq "aarch64") {
            $FFmpegDir = resolve-path "{{FFMPEG_DIR}}\bin\arm64"
        } else {
            $FFmpegDir = resolve-path "{{FFMPEG_DIR}}\bin\x64"
        }
    }

    # Copy Qt
    xcopy /Y "$QtDir\plugins\platforms\qwindows.dll"                                                 "$TargetDir\platforms\"
    xcopy /Y "$QtDir\plugins\iconengines\qsvgicon.dll"                                               "$TargetDir\iconengines\"
    xcopy /Y "$QtDir\plugins\imageformats\qsvg.dll"                                                  "$TargetDir\imageformats\"
    xcopy /Y "$QtDir\plugins\imageformats\qjpeg.dll"                                                 "$TargetDir\imageformats\"
    xcopy /Y "$QtDir\bin\Qt6Core.dll"                                                                "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6Gui.dll"                                                                 "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6Network.dll"                                                             "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6OpenGL.dll"                                                              "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6Qml.dll"                                                                 "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QmlCore.dll"                                                             "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QmlModels.dll"                                                           "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QmlWorkerScript.dll"                                                     "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6Quick.dll"                                                               "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickControls2.dll"                                                      "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickControls2Impl.dll"                                                  "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickControls2Material.dll"                                              "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickControls2MaterialStyleImpl.dll"                                     "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickControls2Basic.dll"                                                 "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickControls2BasicStyleImpl.dll"                                        "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickDialogs2.dll"                                                       "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickDialogs2QuickImpl.dll"                                              "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickDialogs2Utils.dll"                                                  "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickEffects.dll"                                                        "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickTemplates2.dll"                                                     "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6QuickLayouts.dll"                                                        "$TargetDir\"
    xcopy /Y "$QtDir\bin\Qt6Svg.dll"                                                                 "$TargetDir\"

    # Copy QtQuick
    xcopy /Y "$QtDir\qml\QtCore\qmldir"                                                              "$TargetDir\QtCore\"
    xcopy /Y "$QtDir\qml\QtCore\qtqmlcoreplugin.dll"                                                 "$TargetDir\QtCore\"
    xcopy /Y "$QtDir\qml\QtQml\qmldir"                                                               "$TargetDir\QtQml\"
    # Qt 6.7 ships qmlplugin.dll only under QtQml\Base; older Qt also had it here.
    if (Test-Path "$QtDir\qml\QtQml\qmlplugin.dll") { xcopy /Y "$QtDir\qml\QtQml\qmlplugin.dll" "$TargetDir\QtQml\" }
    xcopy /Y "$QtDir\qml\QtQml\qmlmetaplugin.dll"                                                    "$TargetDir\QtQml\"
    xcopy /Y "$QtDir\qml\QtQml\Base\qmldir"                                                          "$TargetDir\QtQml\Base\"
    xcopy /Y "$QtDir\qml\QtQml\Base\qmlplugin.dll"                                                   "$TargetDir\QtQml\Base\"
    xcopy /Y "$QtDir\qml\QtQml\Models\qmldir"                                                        "$TargetDir\QtQml\Models\"
    xcopy /Y "$QtDir\qml\QtQml\Models\modelsplugin.dll"                                              "$TargetDir\QtQml\Models\"
    xcopy /Y "$QtDir\qml\QtQml\WorkerScript\qmldir"                                                  "$TargetDir\QtQml\WorkerScript\"
    xcopy /Y "$QtDir\qml\QtQml\WorkerScript\workerscriptplugin.dll"                                  "$TargetDir\QtQml\WorkerScript\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Basic\*.qml"                                               "$TargetDir\QtQuick\Controls\Basic\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Basic\qmldir"                                              "$TargetDir\QtQuick\Controls\Basic\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Basic\qtquickcontrols2basicstyleplugin.dll"                "$TargetDir\QtQuick\Controls\Basic\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Basic\impl\qmldir"                                         "$TargetDir\QtQuick\Controls\Basic\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Basic\impl\qtquickcontrols2basicstyleimplplugin.dll"       "$TargetDir\QtQuick\Controls\Basic\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\impl\qmldir"                                               "$TargetDir\QtQuick\Controls\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\impl\qtquickcontrols2implplugin.dll"                       "$TargetDir\QtQuick\Controls\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Material\*.qml"                                            "$TargetDir\QtQuick\Controls\Material\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Material\qmldir"                                           "$TargetDir\QtQuick\Controls\Material\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Material\qtquickcontrols2materialstyleplugin.dll"          "$TargetDir\QtQuick\Controls\Material\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Material\impl\*.qml"                                       "$TargetDir\QtQuick\Controls\Material\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Material\impl\qmldir"                                      "$TargetDir\QtQuick\Controls\Material\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\Material\impl\qtquickcontrols2materialstyleimplplugin.dll" "$TargetDir\QtQuick\Controls\Material\impl\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\qmldir"                                                    "$TargetDir\QtQuick\Controls\"
    xcopy /Y "$QtDir\qml\QtQuick\Controls\qtquickcontrols2plugin.dll"                                "$TargetDir\QtQuick\Controls\"
    xcopy /Y "$QtDir\qml\QtQuick\Dialogs\qmldir"                                                     "$TargetDir\QtQuick\Dialogs\"
    xcopy /Y "$QtDir\qml\QtQuick\Dialogs\qtquickdialogsplugin.dll"                                   "$TargetDir\QtQuick\Dialogs\"
    xcopy /Y "$QtDir\qml\QtQuick\Dialogs\quickimpl\qml\+Material\*.qml"                              "$TargetDir\QtQuick\Dialogs\quickimpl\qml\+Material\"
    xcopy /Y "$QtDir\qml\QtQuick\Dialogs\quickimpl\qml\*.qml"                                        "$TargetDir\QtQuick\Dialogs\quickimpl\qml\"
    xcopy /Y "$QtDir\qml\QtQuick\Dialogs\quickimpl\qmldir"                                           "$TargetDir\QtQuick\Dialogs\quickimpl\"
    xcopy /Y "$QtDir\qml\QtQuick\Dialogs\quickimpl\qtquickdialogs2quickimplplugin.dll"               "$TargetDir\QtQuick\Dialogs\quickimpl\"
    xcopy /Y "$QtDir\qml\QtQuick\Effects\effectsplugin.dll"                                          "$TargetDir\QtQuick\Effects\"
    xcopy /Y "$QtDir\qml\QtQuick\Effects\qmldir"                                                     "$TargetDir\QtQuick\Effects\"
    xcopy /Y "$QtDir\qml\QtQuick\Layouts\qmldir"                                                     "$TargetDir\QtQuick\Layouts\"
    xcopy /Y "$QtDir\qml\QtQuick\Layouts\qquicklayoutsplugin.dll"                                    "$TargetDir\QtQuick\Layouts\"
    xcopy /Y "$QtDir\qml\QtQuick\qmldir"                                                             "$TargetDir\QtQuick\"
    xcopy /Y "$QtDir\qml\QtQuick\qtquick2plugin.dll"                                                 "$TargetDir\QtQuick\"
    xcopy /Y "$QtDir\qml\QtQuick\Templates\qmldir"                                                   "$TargetDir\QtQuick\Templates\"
    xcopy /Y "$QtDir\qml\QtQuick\Templates\qtquicktemplates2plugin.dll"                              "$TargetDir\QtQuick\Templates\"
    xcopy /Y "$QtDir\qml\QtQuick\Window\qmldir"                                                      "$TargetDir\QtQuick\Window\"
    xcopy /Y "$QtDir\qml\QtQuick\Window\quickwindowplugin.dll"                                       "$TargetDir\QtQuick\Window\"

    # Copy ffmpeg
    xcopy /Y "$FFmpegDir\avcodec-*.dll"     "$TargetDir\"
    xcopy /Y "$FFmpegDir\avdevice-*.dll"    "$TargetDir\"
    xcopy /Y "$FFmpegDir\avfilter-*.dll"    "$TargetDir\"
    xcopy /Y "$FFmpegDir\avformat-*.dll"    "$TargetDir\"
    xcopy /Y "$FFmpegDir\avutil-*.dll"      "$TargetDir\"
    xcopy /Y "$FFmpegDir\swresample-*.dll"  "$TargetDir\"
    xcopy /Y "$FFmpegDir\swscale-*.dll"     "$TargetDir\"
    # xcopy /Y "$FFmpegDir\postproc-*.dll"  "$TargetDir\"

    # Copy OpenCV
    xcopy /Y "$OpenCVDir\opencv_calib*.dll"      "$TargetDir\"
    xcopy /Y "$OpenCVDir\opencv_cor*.dll"        "$TargetDir\"
    xcopy /Y "$OpenCVDir\opencv_features*.dll"   "$TargetDir\"
    xcopy /Y "$OpenCVDir\opencv_flan*.dll"       "$TargetDir\"
    xcopy /Y "$OpenCVDir\opencv_imgpro*.dll"     "$TargetDir\"
    xcopy /Y "$OpenCVDir\opencv_vide*.dll"       "$TargetDir\"
    xcopy /Y "$OpenCVDir\z.dll"                  "$TargetDir\"
    # gyroflow-core and opencv_core import the Khronos OpenCL ICD loader; GPU drivers
    # install it in System32, but a clean machine may not have one.
    xcopy /Y "$OpenCVDir\OpenCL.dll"             "$TargetDir\"
    del "$TargetDir\opencv_*videoio*"

    # Copy Gyroflow
    xcopy /Y "$CargoTarget\mdk.dll"                                      "$TargetDir\"
    xcopy /Y "$CargoTarget\mdk-braw.dll"                                 "$TargetDir\"
    xcopy /Y "$CargoTarget\mdk-r3d.dll"                                  "$TargetDir\"
    echo F | xcopy /Y "$CargoTarget\gyroflow.exe"                        "$TargetDir\Gyroflow.exe"
    xcopy /Y "$ProjectDir\_deployment\windows\Gyroflow_with_console.bat" "$TargetDir\"
    if (("{{features}}" -split "[ ,]") -contains "ocio-runtime") {
        # Shared official OCIO prefix and the Qt module used by generated preview shaders.
        [IO.File]::Copy((Join-Path $env:OCIO_ROOT "bin/OpenColorIO_2_4.dll"), (Join-Path $TargetDir "OpenColorIO_2_4.dll"), $true)
        xcopy /Y "$QtDir\bin\Qt6ShaderTools.dll"                           "$TargetDir\"
    }
    $ExeHash = (Get-FileHash -LiteralPath "$CargoTarget\gyroflow.exe" -Algorithm SHA256).Hash.ToLowerInvariant()
    if ((Get-FileHash -LiteralPath "$TargetDir\Gyroflow.exe" -Algorithm SHA256).Hash.ToLowerInvariant() -ne $ExeHash) {
        throw "Staged Gyroflow.exe differs from the cargo output"
    }
    # xcopy /Y /E "$ProjectDir\resources\camera_presets\*"                 "$TargetDir\camera_presets\"
    mkdir "$TargetDir\camera_presets\" -Force
    echo F | xcopy /Y "$ProjectDir\resources\camera_presets\profiles.cbor.gz"  "$TargetDir\camera_presets\profiles.cbor.gz"

    # D3DCompiler_47.dll is not staged: Windows 10 and later ship it in System32,
    # which is where Qt loads it from, and the app-local copies had no clear terms.

    # Copy one redistributable set from the active VS toolchain, never System32.
    if (-not $Env:VCToolsRedistDir) { throw "Run deploy in a Visual Studio developer environment (VCToolsRedistDir is required)" }
    $RedistArch = if ("{{Arch}}" -eq "aarch64") { "arm64" } else { "x64" }
    $CRTDirectories = @(Get-ChildItem -Directory (Join-Path (Join-Path $Env:VCToolsRedistDir $RedistArch) "Microsoft.VC14*.CRT"))
    if ($CRTDirectories.Count -ne 1) { throw "Expected exactly one $RedistArch VC redistributable folder" }
    $CRTDirectory = $CRTDirectories[0].FullName
    xcopy /Y "$CRTDirectory\*.dll" "$TargetDir\"
    # shaderc_shared.dll is not staged: MDK needs it only for its optional Vulkan
    # renderer, and the upstream download has no recorded provenance or notice.
    # The stage folder is reused between deploys, so clear copies left by older recipes.
    Remove-Item -LiteralPath "$TargetDir\d3dcompiler_47.dll", "$TargetDir\shaderc_shared.dll", "$TargetDir\opengl32sw.dll" -ErrorAction SilentlyContinue

    7z a $ArchivePath $TargetDir\*
    if ($LASTEXITCODE -ne 0) { throw "7z failed" }
    # Write only after every required copy and the archive succeeded.
    $EndStatus = git status --porcelain
    if ($LASTEXITCODE -ne 0) { throw "Cannot read final source status" }
    $EndCommit = git rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw "Cannot read final source commit" }
    $Dirty = $Dirty -or [bool]$EndStatus -or ($EndCommit -ne $Commit)
    # The lens database is untracked build input (src/core/build.rs; GYROFLOW_LENS_PROFILES).
    $LensFile = Get-Item -LiteralPath "$TargetDir\camera_presets\profiles.cbor.gz"
    $LensProfiles = [ordered]@{ mode = $(if ($Env:GYROFLOW_LENS_PROFILES) { $Env:GYROFLOW_LENS_PROFILES } else { "latest" });
                                path = "resources/camera_presets/profiles.cbor.gz"; bytes = $LensFile.Length;
                                sha256 = (Get-FileHash -LiteralPath $LensFile.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
    [ordered]@{ commit = $Commit; dirty = $Dirty; target = $Target;
                features = "{{features}}"; default_features = ("{{default_features}}" -eq "true"); exe_sha256 = $ExeHash; crt_source = $CRTDirectory;
                lens_profiles = $LensProfiles } |
        ConvertTo-Json | Set-Content -Encoding ascii $ReceiptPath

[no-cd]
bundle:
    #!powershell
    $ProgressPreference = 'SilentlyContinue'
    $ErrorActionPreference = 'Stop'
    function Invoke-Environment { param([Parameter(Mandatory=$true)] [string] $Command)
        $Command = "`"" + $Command + "`""
        cmd /c "$Command > nul 2>&1 && set" | . { process {
            if ($_ -match '^([^=]+)=(.*)') { [System.Environment]::SetEnvironmentVariable($matches[1], $matches[2]) }
        }}
    }

    $TargetDir  = resolve-path "{{ProjectDir}}\_deployment\_binaries\win64"
    $ProjectDir = resolve-path "{{ProjectDir}}"
    cd $ProjectDir\_deployment\windows\

    if (-Not (Get-Command "makeappx.exe" -ErrorAction SilentlyContinue)) {
        $VSPath = "`"${Env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe`" -latest -property installationPath"
        $VSPath = iex "& $VSPath"
        Invoke-Environment "$VSPath\VC\Auxiliary\Build\vcvars64.bat"
    }

    # Bundle BRAW and RED SDK
    if ("{{Arch}}" -eq "x86_64") {
        if (-not (Test-Path -Path "$TargetDir\REDR3D-x64.dll")) {
            Invoke-WebRequest -URI "https://api.gyroflow.xyz/sdk/RED_SDK_Windows_9.1.2.tar.gz" -OutFile tmp.tar.gz
            7z x tmp.tar.gz
            7z x -o"$TargetDir\" tmp.tar
            Remove-Item -Path tmp.ta* -Force
        }
        if (-not (Test-Path -Path "$TargetDir\BlackmagicRawAPI.dll")) {
            Invoke-WebRequest -URI "https://api.gyroflow.xyz/sdk/Blackmagic_RAW_SDK_Windows_5.0.0.tar.gz" -OutFile tmp.tar.gz
            7z x tmp.tar.gz
            7z x -o"$TargetDir\" tmp.tar
            Remove-Item -Path tmp.ta* -Force
        }
    }

    # Generate self-signed key
    # $cert = New-SelfSignedCertificate -Subject "CN=10F1B828-8298-48D5-8164-662492DBDECB" -DnsName 29160AdrianRoss.Gyroflow -Type CodeSigning -CertStoreLocation Cert:\CurrentUser\My
    # $CertPassword = ConvertTo-SecureString -String "$Env:MS_STORE_SIGNING_PASS" -Force -AsPlainText
    # Export-PfxCertificate -Cert "cert:\CurrentUser\My\$($cert.Thumbprint)" -FilePath "msix_signing_key.pfx" -Password $CertPassword

    # Build .msi installer
    # msbuild.exe /p:Configuration=Release -Restore
    # MsixPackagingTool.exe create-package --template installer_msix.xml

    # Build .msix
    Remove-Item -Path "..\_binaries\Gyroflow-{{NameSuffix}}.msix" -ErrorAction SilentlyContinue
    mkdir -Force "bundle"
    cp -Recurse -Force $TargetDir\* bundle\
    cp -Recurse -Force Assets bundle\Assets
    cp -Force AppxManifest.xml bundle\

    # Apps are not allowed to have a Version with a revision number other than zero specified in the app manifest.
    if ("$Env:GITHUB_RUN_NUMBER") {
        $VersionNoDots = "{{ProjectVersion}}" -replace "[^0-9\.]", '' -replace "\.([0-9]+)$", '$1'
        (Get-Content bundle\AppxManifest.xml) -replace 'Identity Version="[0-9\.]+"', "Identity Version=`"$VersionNoDots.$Env:GITHUB_RUN_NUMBER.0`"" | Out-File bundle\AppxManifest.xml -Encoding Utf8
    }

    if ("{{Arch}}" -eq "aarch64") {
        (Get-Content bundle\AppxManifest.xml) -replace 'ProcessorArchitecture="x64"', 'ProcessorArchitecture="arm64"' | Out-File bundle\AppxManifest.xml -Encoding Utf8
    }

    makepri.exe createconfig /cf priconfig.xml /dq en-us
    makepri.exe new /pr bundle\Assets\ /cf priconfig.xml /mn bundle\AppxManifest.xml /of bundle\resources.pri /o

    makeappx.exe pack /d bundle /p ..\_binaries\Gyroflow-{{NameSuffix}}.msix
    signtool.exe sign /f msix_signing_key.pfx /p $Env:MS_STORE_SIGNING_PASS /fd sha256 ..\_binaries\Gyroflow-{{NameSuffix}}.msix

    # To bundle
    # makeappx.exe bundle /d bundle /p Gyroflow.msixbundle
    # signtool.exe sign /fd sha256 /a /f msix_signing_key.pfx /p $Env:MS_STORE_SIGNING_PASS Gyroflow.msixbundle

    Remove-Item -Path "priconfig.xml" -ErrorAction SilentlyContinue
    Remove-Item -Path "bundle" -Recurse -ErrorAction SilentlyContinue
