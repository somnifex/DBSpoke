// 仅统计本轮桌面进程的句柄类型，不采集对象名、路径或内存内容。
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class WindowsSessionHandles {
    [DllImport("kernel32.dll")] static extern bool DuplicateHandle(IntPtr process, IntPtr handle, IntPtr target, out SafeFileHandle copy, uint rights, bool inherit, uint options);
    [DllImport("kernel32.dll")] static extern uint GetFileType(SafeFileHandle file);
    [DllImport("kernel32.dll")] static extern bool GetFileInformationByHandle(SafeFileHandle file, out DiskInfo info);

    // BY_HANDLE_FILE_INFORMATION。卷号和索引只用于本次快照内去重。
    [StructLayout(LayoutKind.Explicit, Size = 52)]
    struct DiskInfo {
        [FieldOffset(0)] public uint Attributes;
        [FieldOffset(28)] public uint Volume;
        [FieldOffset(44)] public uint High;
        [FieldOffset(48)] public uint Low;
    }
    [DllImport("kernel32.dll")] static extern int PssCaptureSnapshot(IntPtr process, uint flags, uint context, out IntPtr snapshot);
    [DllImport("kernel32.dll")] static extern int PssFreeSnapshot(IntPtr process, IntPtr snapshot);
    [DllImport("kernel32.dll")] static extern int PssWalkMarkerCreate(IntPtr allocator, out IntPtr marker);
    [DllImport("kernel32.dll")] static extern int PssWalkMarkerFree(IntPtr marker);
    [DllImport("kernel32.dll")] static extern int PssWalkSnapshot(IntPtr snapshot, int kind, IntPtr marker, out Entry entry, int size);

    // Windows SDK processsnapshot.h，x64 PSS_HANDLE_ENTRY。
    [StructLayout(LayoutKind.Explicit, Size = 136)]
    struct Entry {
        [FieldOffset(0)] public IntPtr Handle;
        [FieldOffset(12)] public uint Type;
        [FieldOffset(28)] public uint GrantedAccess;
        [FieldOffset(56)] public ushort TypeLength;
        [FieldOffset(64)] public IntPtr TypeName;
    }

    static void Check(int code) {
        if (code != 0) throw new Win32Exception(code);
    }

    // 仅保留已有的 FILE_READ_ATTRIBUTES，不请求文件内容读取权限。
    static string FileType(IntPtr process, Entry entry, HashSet<(uint,uint,uint)> seen) {
        if (!DuplicateHandle(process, entry.Handle, new IntPtr(-1), out var copy, entry.GrantedAccess & 0x80u, false, 0))
            return "FileUnavailable";
        using (copy) {
            switch (GetFileType(copy)) {
                case 1:
                    if (!GetFileInformationByHandle(copy, out var info)) return "FileDiskUnknown";
                    var kind = (info.Attributes & 0x10) != 0 ? "DiskDirectory" : "DiskFile";
                    if (info.High == 0 && info.Low == 0) return kind + "Unidentified";
                    return seen.Add((info.Volume, info.High, info.Low)) ? kind : kind + "Repeat";
                case 2: return "FileChar";
                case 3: return "FilePipe";
                default: return "FileUnknown";
            }
        }
    }

    public static Dictionary<string,int> Count(IntPtr process) {
        string[] types = {"Other", "Process", "Thread", "Mutex", "Event", "Section", "Semaphore"};
        var counts = new Dictionary<string,int>();
        var seen = new HashSet<(uint,uint,uint)>();
        // 只请求句柄、基本信息与类型信息，排除 PSS_CAPTURE_HANDLE_NAME_INFORMATION。
        Check(PssCaptureSnapshot(process, 0x04 | 0x10 | 0x20, 0, out var snapshot));
        try {
            Check(PssWalkMarkerCreate(IntPtr.Zero, out var marker));
            try {
                while (true) {
                    int rc = PssWalkSnapshot(snapshot, 2, marker, out var entry, Marshal.SizeOf<Entry>());
                    if (rc == 259) return counts; // ERROR_NO_MORE_ITEMS
                    Check(rc);
                    var name = entry.Type < types.Length ? types[entry.Type] : types[0];
                    if (entry.Type == 0 && entry.TypeName != IntPtr.Zero && entry.TypeLength > 0 && entry.TypeLength <= 128)
                        name = Marshal.PtrToStringUni(entry.TypeName, entry.TypeLength / 2).TrimEnd((char)0);
                    if (name == "File") name = FileType(process, entry, seen);
                    counts.TryGetValue(name, out int count);
                    counts[name] = count + 1;
                }
            } finally { Check(PssWalkMarkerFree(marker)); }
        } finally { Check(PssFreeSnapshot(new IntPtr(-1), snapshot)); }
    }
}
