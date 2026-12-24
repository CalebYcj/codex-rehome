import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import App from "./App";

const api = vi.hoisted(() => ({
  applyRestore: vi.fn(),
  buildRestorePlan: vi.fn(),
  createPackage: vi.fn(),
  discoverCodex: vi.fn(),
  inspectPackage: vi.fn(),
  listTransactions: vi.fn(),
  openPath: vi.fn(),
  openRestoredThread: vi.fn(),
  rollbackTransaction: vi.fn(),
  selectRestoreDestinations: vi.fn(),
}));

const updater = vi.hoisted(() => ({
  checkForUpdates: vi.fn(),
  installCheckedUpdate: vi.fn(),
}));

vi.mock("./lib/api", () => api);
vi.mock("./lib/updater", () => updater);

import {
  inventory,
  preview,
  basePlan,
  committedTransaction,
} from "./test/fixtures";

beforeEach(() => {
  vi.resetAllMocks();
  window.localStorage.clear();
  api.discoverCodex.mockResolvedValue(inventory);
  api.listTransactions.mockResolvedValue({ transactions: [], warnings: [] });
  api.inspectPackage.mockResolvedValue(preview);
  api.selectRestoreDestinations.mockResolvedValue({
    selection_id: "13131313-1313-4131-8131-131313131313",
    target_codex_home: inventory.codex_home,
    projects_root: "C:\\Restored Projects",
    backup_root: "C:\\ReHome Backups",
  });
  api.buildRestorePlan.mockResolvedValue(basePlan);
  api.openPath.mockResolvedValue(undefined);
  api.openRestoredThread.mockResolvedValue("registered");
  api.rollbackTransaction.mockResolvedValue({
    transaction_id: committedTransaction.transaction_id,
    completed_at: "2026-07-23T09:10:00Z",
    restored_files: 8,
    success: true,
  });
  api.applyRestore.mockResolvedValue({
    transaction_id: committedTransaction.transaction_id,
    package_id: preview.manifest.package_id,
    completed_at: "2026-07-23T09:05:00Z",
    restored_files: 8,
    restored_bytes: 4096,
    registrations: [],
    verification: {
      package_checksum_valid: true,
      files_valid: true,
      sessions_valid: true,
      session_index_valid: true,
      sqlite_threads_valid: true,
      path_mapping_valid: true,
      forbidden_files_absent: true,
      project_files_valid: true,
      app_registration_valid: true,
      app_visible_ready: true,
    },
  });
  updater.checkForUpdates.mockResolvedValue({
    status: "current",
    currentVersion: "0.1.4",
  });
  updater.installCheckedUpdate.mockResolvedValue(undefined);
});

async function toggleLanguage(user: ReturnType<typeof userEvent.setup>) {
  await user.click(
    screen.getByRole("button", { name: /更多选项|More options/ }),
  );
  await user.click(screen.getByRole("menuitem", { name: /English|中文/ }));
}

it("uses the shared house logo without changing the home button accessibility", async () => {
  render(<App />);
  const home = await screen.findByRole("button", { name: "ReHome 首页" });
  const mark = home.querySelector("img.brand-mark");
  expect(mark).toHaveAttribute("alt", "");
  expect(mark).toHaveAttribute("aria-hidden", "true");
  expect(mark?.getAttribute("src")).toBe(new URL("../brand-mark.svg", import.meta.url).href);
  expect(mark).toHaveAttribute("width", "33");
  expect(mark).toHaveAttribute("height", "33");
});
async function openSettings(user: ReturnType<typeof userEvent.setup>) {
  await user.click(
    screen.getByRole("button", { name: /更多选项|More options/ }),
  );
  await user.click(
    screen.getByRole("menuitem", { name: /设置与关于|Settings & about/ }),
  );
}
async function openReceive(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: "前往导入" }));
  await user.click(screen.getByRole("button", { name: "选择迁移包" }));
  await screen.findByText("macOS");
  await user.click(screen.getByRole("button", { name: /^(继续|Continue)$/ }));
  await user.click(screen.getByRole("button", { name: "选择项目保存位置" }));
  await user.click(screen.getByRole("button", { name: "预览导入内容" }));
  await screen.findByText("projects/rehome-app/README.md");
}

describe("ReHome Desktop workflows", () => {
  it("switches the complete workspace to English and remembers the choice", async () => {
    const user = userEvent.setup();
    const firstRender = render(<App />);

    await toggleLanguage(user);
    expect(
      screen.getByRole("heading", { name: "Bring your work with you." }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Go to Export" }),
    ).toBeInTheDocument();
    expect(screen.getByText("This device is ready")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Go to Export" }));
    expect(
      screen.getByRole("heading", { name: "What would you like to bring?" }),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Back" })).toBeVisible();
    expect(
      screen.getByRole("heading", {
        name: "Select projects and conversations",
      }),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "ReHome Home" }));
    await user.click(screen.getByRole("button", { name: "Go to Import" }));
    expect(
      screen.getByRole("heading", { name: "Open your migration package" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("heading", { name: "Choose migration package" }),
    ).toBeInTheDocument();

    firstRender.unmount();
    render(<App />);
    expect(
      screen.getByRole("heading", { name: "Bring your work with you." }),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "More options" }));
    expect(screen.getByRole("menuitem", { name: "中文" })).toBeInTheDocument();
  });
  it("shows the detected Codex home and content counts", async () => {
    render(<App />);

    expect(
      await screen.findByText("C:\\Users\\Me\\.codex"),
    ).toBeInTheDocument();
    const counts = screen.getByLabelText("内容数量");
    expect(counts).toHaveTextContent("2 个项目");
    expect(counts).toHaveTextContent("5 个对话");
    expect(counts).toHaveTextContent("3 个技能");
    expect(counts).toHaveTextContent("2 个插件");
    expect(counts).toHaveTextContent("4 张生成图片");
  });

  it.each([
    ["rollback_failed", "回滚失败"],
    ["prepared", "已准备"],
  ] as const)("shows %s as %s in the recent handoff", async (status, label) => {
    api.listTransactions.mockResolvedValue({
      transactions: [{ ...committedTransaction, status }],
      warnings: [],
    });

    render(<App />);

    expect(await screen.findByText(new RegExp(label))).toBeInTheDocument();
  });

  it("allows project files and conversations to be selected independently", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往导出" }));
    const createButton = screen.getByRole("button", { name: "继续" });
    expect(createButton).toBeDisabled();

    await user.click(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    );
    expect(createButton).toBeEnabled();

    await user.click(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    );
    expect(createButton).toBeDisabled();
    await user.click(
      screen.getByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    );
    expect(createButton).toBeEnabled();
  });

  it("groups conversations under project accordions and keeps unassociated chats separate", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往导出" }));
    expect(
      screen.queryByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    ).toBeNull();

    await user.click(
      screen.getByRole("button", { name: "展开项目 rehome-app" }),
    );

    expect(
      screen.getByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    ).toBeVisible();
    expect(
      screen.queryByRole("checkbox", { name: "选择对话 General workflow" }),
    ).toBeNull();
    expect(
      screen.queryByRole("checkbox", { name: "选择对话 Notes workflow" }),
    ).toBeNull();

    await user.click(
      screen.getByRole("button", { name: "展开项目 未归属项目的对话" }),
    );
    expect(
      screen.getByRole("checkbox", { name: "选择对话 General workflow" }),
    ).toBeVisible();
  });

  it("expands a project without selecting its files", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往导出" }));

    expect(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    ).toBeNull();
    await user.click(
      screen.getByRole("button", { name: "展开项目 rehome-app" }),
    );
    expect(
      screen.getByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    ).not.toBeChecked();
  });

  it("selects every project conversation by default and allows individual removal", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));

    await user.click(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    );
    const conversation = screen.getByRole("checkbox", {
      name: "选择对话 Desktop workflow",
    });
    expect(conversation).toBeChecked();

    await user.click(conversation);
    expect(conversation).not.toBeChecked();
    expect(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    ).toBeChecked();
  });

  it("selects and clears every migration item with the global select control", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));

    const selectAll = screen.getByRole("checkbox", { name: "全选迁移内容" });
    await user.click(selectAll);

    expect(selectAll).toBeChecked();
    expect(screen.getByRole("button", { name: "继续" })).toBeEnabled();

    await user.click(selectAll);

    expect(selectAll).not.toBeChecked();
    expect(screen.getByRole("button", { name: "继续" })).toBeDisabled();
  });

  it("keeps conversations selectable when a registered project folder was deleted", async () => {
    const user = userEvent.setup();
    api.discoverCodex.mockResolvedValue({
      ...inventory,
      projects: inventory.projects.map((project) =>
        project.name === "notes"
          ? { ...project, source_available: false }
          : project,
      ),
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));

    expect(
      screen.getByRole("checkbox", { name: "选择项目 notes" }),
    ).toBeDisabled();
    expect(
      screen.getByText("项目文件夹已不存在，仅可迁移下面的对话"),
    ).toBeVisible();

    await user.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(
      screen.getByRole("button", { name: "选择保存位置并创建" }),
    );

    expect(api.createPackage).toHaveBeenCalledWith(
      expect.objectContaining({
        project_ids: [inventory.projects[0].project_id],
        conversation_ids: inventory.conversations.map(
          (conversation) => conversation.task_id,
        ),
      }),
      expect.any(Function),
    );
  });

  it("can remove only conversations blocked by missing or cyclic history", async () => {
    const user = userEvent.setup();
    const base = inventory.conversations[0];
    const fork = (id: string, source: string) => ({
      ...base,
      task_id: id,
      title: id,
      classification: {
        parent_task_id: source,
        required_source_id: source,
        fork_only: true,
        agent_path: null,
        agent_nickname: null,
        depth: null,
      },
    });
    const valid = fork("valid-fork", base.task_id);
    api.discoverCodex.mockResolvedValue({
      ...inventory,
      conversations: [
        base, valid, fork("missing-fork", "missing-source"),
        { ...base, task_id: "bad", title: "冲突对话", classification: {
          ...valid.classification, history_invalid: true, required_source_id: null,
        } },
        fork("blocked-child", "bad"),
        fork("cycle-one", "cycle-two"), fork("cycle-two", "cycle-one"),
        fork("cycle-child", "cycle-one"),
      ],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    expect(screen.getByRole("button", { name: "继续" })).toBeDisabled();
    expect(screen.getByText(/冲突对话 · 历史引用不一致/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "取消选择 6 条受阻对话" }));
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    expect(api.createPackage).toHaveBeenCalledWith(
      expect.objectContaining({
        project_ids: inventory.projects.map((project) => project.project_id),
        conversation_ids: [base.task_id, valid.task_id],
      }),
      expect.any(Function),
    );
  });

  it("uses verified same-chat segments without selecting physical IDs", async () => {
    const user = userEvent.setup();
    const base = inventory.conversations[0];
    const name = `rollout-2026-12-08T12-00-00-${base.task_id}`;
    const activePath = `codex/sessions/2026/12/08/${name}_aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa.jsonl`;
    api.discoverCodex.mockResolvedValue({
      ...inventory,
      conversation_paths: [
        `${inventory.codex_home}/sessions/2026/12/08/${name}.jsonl.zst`,
      ],
      unsupported_conversation_paths: [],
      conversations: [{
        ...base,
        archive_path: activePath,
        classification: {
          parent_task_id: base.task_id,
          required_source_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
          linked_segments: true,
          fork_only: true,
          agent_path: null,
          agent_nickname: null,
          depth: null,
        },
      }],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    expect(screen.getByText("找到同一会话的历史片段，创建迁移包时会校验并一起保存。")).toBeVisible();
    expect(screen.queryByText("对话依赖形成循环，暂时无法导出。")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "继续" })).toBeEnabled();
  });

  it("allows a conversation-only package without selecting project files", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(
      screen.getByRole("button", { name: "展开项目 rehome-app" }),
    );
    await user.click(
      screen.getByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    );
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(
      screen.getByRole("button", { name: "选择保存位置并创建" }),
    );

    expect(api.createPackage).toHaveBeenCalledWith(
      {
        project_ids: [],
        conversation_ids: ["44444444-4444-4444-4444-444444444444"],
        skill_ids: [],
        plugin_ids: [],
        generated_image_ids: [],
      },
      expect.any(Function),
    );
  });

  it("does not misreport deferred project file counts as zero files", async () => {
    const user = userEvent.setup();
    api.discoverCodex.mockResolvedValue({
      ...inventory,
      projects: inventory.projects.map((project) =>
        project.name === "rehome-app" ? { ...project, file_count: 0 } : project,
      ),
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往导出" }));

    expect(screen.getByText("1 个对话 · 项目文件将在打包时统计")).toBeVisible();
  });

  it("prepares a conversation-only import without asking for a project folder", async () => {
    const user = userEvent.setup();
    const conversationOnlyPreview = {
      ...preview,
      manifest: {
        ...preview.manifest,
        counts: {
          ...preview.manifest.counts,
          projects: 0,
          project_files: 0,
          conversations: 1,
        },
        projects: [],
      },
    };
    const automaticLocations = {
      selection_id: "91919191-9191-4191-8191-919191919191",
      target_codex_home: inventory.codex_home,
      projects_root: "C:\\Users\\Me\\ReHome Projects",
      backup_root: "C:\\ReHome Backups",
    };
    api.inspectPackage.mockResolvedValue(conversationOnlyPreview);
    api.selectRestoreDestinations.mockResolvedValue(automaticLocations);
    api.buildRestorePlan.mockResolvedValue({
      ...basePlan,
      projects_root: automaticLocations.projects_root,
      operations: [
        {
          package_source: "codex/session_index.jsonl",
          target: `${inventory.codex_home}\\session_index.jsonl`,
          expected_previous_hash: null,
          action: "update",
          rollback_required: true,
        },
      ],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往导入" }));
    await user.click(screen.getByRole("button", { name: "选择迁移包" }));

    await user.click(await screen.findByRole("button", { name: "继续" }));
    expect(screen.getByText("迁移包不含项目文件，无需选择")).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "选择项目保存位置" }),
    ).toBeNull();
    expect(api.selectRestoreDestinations).toHaveBeenCalledWith(
      conversationOnlyPreview.selection_id,
    );

    await user.click(screen.getByRole("button", { name: "预览导入内容" }));

    expect(api.buildRestorePlan).toHaveBeenCalledWith(
      conversationOnlyPreview.selection_id,
      automaticLocations.selection_id,
      undefined,
    );
    await user.click(screen.getByText("查看文件变更"));
    expect(await screen.findByText("codex/session_index.jsonl")).toBeVisible();
    expect(screen.queryByText("目标项目目录")).toBeNull();
    expect(screen.queryByText(/选择项目的上级文件夹/)).toBeNull();
  });

  it.each([
    [
      "private staging cannot be inside a source project or package output directory; conflicting source project: C:\\Users\\Me",
      "临时目录与所选目录重叠",
    ],
    [
      "symbolic links are not allowed in selected Codex bundles: C:\\Skills\\linked.txt",
      "所选 Skill 或插件包含符号链接",
    ],
  ])(
    "explains export safety failures without hiding the original path: %s",
    async (message, guidance) => {
      const user = userEvent.setup();
      api.createPackage.mockRejectedValue({ code: "package_invalid", message });
      render(<App />);
      await screen.findByText(inventory.codex_home);
      await user.click(screen.getByRole("button", { name: "前往导出" }));
      await user.click(
        screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
      );
      await user.click(screen.getByRole("button", { name: "继续" }));
      await user.click(
        screen.getByRole("button", { name: "选择保存位置并创建" }),
      );
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent(guidance);
      expect(alert).toHaveTextContent(message);
      expect(
        screen.getByRole("button", { name: "选择保存位置并创建" }),
      ).toBeEnabled();
      expect(api.openPath).not.toHaveBeenCalled();
    },
  );

  it("explains export disk space using the actual staging location", async () => {
    const user = userEvent.setup();
    const message = "export disk space insufficient; staging: D:\\Transfers\\.rehome-stage-test; package output directory: D:\\Transfers";
    api.createPackage.mockRejectedValue({ code: "disk_space_insufficient", message });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("checkbox", { name: "选择项目 rehome-app" }));
    await user.click(screen.getByRole("button", { name: "继续" }));
    expect(screen.getByText(/勾选项目会包含项目文件/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("减少对话数量不一定能缩小包");
    expect(alert).toHaveTextContent(message);
    expect(screen.getByRole("button", { name: "选择保存位置并创建" })).toBeEnabled();
  });

  it("reveals a newly created package so the user can find it", async () => {
    const user = userEvent.setup();
    api.createPackage.mockResolvedValue({
      package_path: "C:\\Transfers\\handoff.rehome",
      package_id: "56565656-5656-4656-8656-565656565656",
      bytes_written: 4096,
      counts: preview.manifest.counts,
      archive_hash: "created-package-hash",
      reveal_id: "57575757-5757-4757-8757-575757575757",
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    );
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(
      screen.getByRole("button", { name: "选择保存位置并创建" }),
    );

    expect(api.openPath).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "在文件夹中显示" }));
    expect(api.openPath).toHaveBeenCalledWith(
      "57575757-5757-4757-8757-575757575757",
    );
    expect(screen.getByText("handoff.rehome")).toBeVisible();
    expect(
      screen.getByText("C:\\Transfers\\handoff.rehome"),
    ).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "返回" }));
    expect(
      screen.getByRole("heading", { name: "确认要带走的内容" }),
    ).toBeVisible();
    expect(api.createPackage).toHaveBeenCalledOnce();
    await user.click(
      screen.getByRole("button", { name: "选择保存位置并创建" }),
    );
    expect(api.createPackage).toHaveBeenCalledTimes(2);
  });

  it("shows native export stages and blocks updates until the operation finishes", async () => {
    const user = userEvent.setup();
    const pending = deferred<null>();
    api.createPackage.mockReturnValue(pending.promise);
    updater.checkForUpdates.mockResolvedValue({
      status: "available",
      currentVersion: "0.1.4",
      version: "0.1.5",
      notes: null,
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openSettings(user);
    const updateButton = await screen.findByRole("button", {
      name: "更新到 0.1.5",
    });
    await user.click(screen.getByRole("button", { name: "ReHome 首页" }));

    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(
      screen.getByRole("checkbox", { name: "选择项目 rehome-app" }),
    );
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(
      screen.getByRole("button", { name: "选择保存位置并创建" }),
    );

    expect(updateButton).toBeDisabled();
    expect(screen.getByText("请先完成当前迁移")).toBeInTheDocument();
    expect(
      within(screen.getByRole("main")).getByRole("status"),
    ).toHaveTextContent(
      "请选择迁移包的保存位置。",
    );
    const onStage = api.createPackage.mock.calls[0][1];
    for (const [stage, label] of [
      ["preparing", "正在检查所选内容"],
      ["staging", "正在整理迁移内容"],
      ["writing", "正在写入迁移包"],
      ["verifying", "正在校验迁移包"],
    ] as const) {
      act(() => onStage(stage));
      expect(
        within(screen.getByRole("main")).getByRole("status"),
      ).toHaveTextContent(label);
    }
    expect(
      within(screen.getByRole("contentinfo", { name: "版本与更新" })).getByRole(
        "button",
      ),
    ).toBeDisabled();
    expect(screen.getByRole("button", { name: "ReHome 首页" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "更多选项" })).toBeDisabled();

    await act(async () => pending.resolve(null));
    expect(screen.getByRole("heading", { name: "确认要带走的内容" })).toBeVisible();
  });

  it("blocks migration controls while an update is being installed", async () => {
    const user = userEvent.setup();
    const pending = deferred<void>();
    updater.checkForUpdates.mockResolvedValue({
      status: "available",
      currentVersion: "0.1.4",
      version: "0.1.5",
      notes: null,
    });
    updater.installCheckedUpdate.mockReturnValue(pending.promise);
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await openSettings(user);
    const updateButton = await screen.findByRole("button", { name: /0\.1\.5/ });
    await user.click(updateButton);
    await user.click(screen.getByRole("button", { name: "安装并重启" }));

    const workspace = document.querySelector("main.workspace");
    expect(workspace).toHaveAttribute("inert");
    expect(workspace).toHaveAttribute("aria-busy", "true");

    await act(async () => pending.reject(new Error("download failed")));
    expect(workspace).not.toHaveAttribute("inert");
    expect(workspace).toHaveAttribute("aria-busy", "false");
  });

  it("lists optional content and packages only the selected entries", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));

    await user.click(screen.getAllByRole("button", { name: /已选 0 \/ 1/ })[0]);
    await user.click(screen.getByRole("checkbox", { name: "全选 Skills" }));
    expect(screen.getAllByText("imagegen").length).toBeGreaterThan(0);

    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(
      screen.getByRole("button", { name: "选择保存位置并创建" }),
    );
    expect(api.createPackage).toHaveBeenCalledWith(
      {
        project_ids: [],
        conversation_ids: [],
        skill_ids: [inventory.skills[0].content_id],
        plugin_ids: [],
        generated_image_ids: [],
      },
      expect.any(Function),
    );
  });

  it("labels main and subagent conversations and selects only recommended main tasks", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("button", { name: "展开项目 notes" }));

    expect(screen.getByText("子 Agent · L1")).toBeVisible();
    expect(screen.getByText("辅助记录，通常可不迁移")).toBeVisible();
    expect(screen.queryByRole("button", { name: "只选主对话" })).toBeNull();

    await user.click(
      screen.getByRole("button", { name: "展开项目 rehome-app" }),
    );
    await user.click(screen.getByRole("button", { name: "只选主对话" }));
    expect(
      screen.getByRole("checkbox", { name: "选择对话 Desktop workflow" }),
    ).toBeChecked();
    expect(
      screen.getByRole("checkbox", { name: "选择对话 Notes workflow" }),
    ).not.toBeChecked();
  });

  it("shows generated image thumbnails and reveals their source files", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(screen.getByText(/更多内容/));
    await user.click(screen.getAllByRole("button", { name: /已选 0 \/ 1/ })[2]);

    expect(document.querySelector("img.image-thumbnail")).not.toBeNull();
    await user.click(
      screen.getByRole("button", { name: "在文件夹中显示 result.png" }),
    );
    expect(api.openPath).toHaveBeenCalledWith(
      inventory.generated_images[0].reveal_id,
    );
  });

  it("lets the user keep local files to resolve ordinary conflicts", async () => {
    const user = userEvent.setup();
    const conflictPlan = {
      ...basePlan,
      conflict_count: 1,
      operations: [
        {
          ...basePlan.operations[0],
          action: "conflict",
          expected_previous_hash: "different-hash",
        },
      ],
    };
    api.buildRestorePlan
      .mockResolvedValueOnce(conflictPlan)
      .mockResolvedValueOnce({
        ...conflictPlan,
        conflict_count: 0,
        operations: [
          {
            ...conflictPlan.operations[0],
            action: "preserve",
            rollback_required: false,
          },
        ],
      });
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往导入" }));
    await user.click(screen.getByRole("button", { name: "选择迁移包" }));
    await screen.findByText("macOS");

    expect(screen.getByText("macOS")).toBeInTheDocument();
    expect(screen.getByText(/3 个对话/)).toBeInTheDocument();
    expect(screen.getByText("文件完整性校验通过")).toBeInTheDocument();
    expect(screen.getByText("禁用文件 0")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "继续" }));
    expect(screen.getByText("安全备份由 ReHome 自动管理")).toBeInTheDocument();
    expect(screen.getByText(/选择项目的上级文件夹/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "选择项目保存位置" }));
    await user.click(screen.getByRole("button", { name: "预览导入内容" }));
    expect(screen.getByText("冲突 1")).toBeInTheDocument();
    expect(screen.queryByText("事务备份")).toBeNull();
    expect(screen.getAllByText("C:\\Restored Projects").length).toBeGreaterThan(
      0,
    );
    expect(screen.getByText("发现 1 个同名但内容不同的文件。")).toBeVisible();
    expect(
      screen.getByRole("button", { name: "保留新电脑文件（推荐）" }),
    ).toBeEnabled();
    expect(
      screen.getByRole("button", { name: "使用迁移包文件" }),
    ).toBeEnabled();
    expect(screen.getByRole("button", { name: "导入到 Codex" })).toBeDisabled();

    await user.click(
      screen.getByRole("button", { name: "保留新电脑文件（推荐）" }),
    );
    expect(api.applyRestore).not.toHaveBeenCalled();
    await user.click(
      screen.getByRole("button", { name: "应用选择并重新预览" }),
    );

    expect(api.buildRestorePlan).toHaveBeenLastCalledWith(
      preview.selection_id,
      "13131313-1313-4131-8131-131313131313",
      "keep_existing",
    );
    expect(
      await screen.findByText("已选择保留新电脑上的不同文件。"),
    ).toBeVisible();
    expect(screen.getByText("冲突 0")).toBeVisible();
  });

  it("puts blocking conflicts first and labels unresolved structural conflicts", async () => {
    const user = userEvent.setup();
    const conflictPlan = {
      ...basePlan,
      conflict_count: 1,
      operations: [
        basePlan.operations[0],
        {
          ...basePlan.operations[0],
          package_source: "projects/project/files/blocked.txt",
          target: "C:\\Restored Projects\\project\\blocked.txt",
          action: "conflict",
          expected_previous_hash: null,
        },
      ],
    };
    api.buildRestorePlan.mockResolvedValue(conflictPlan);
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await openReceive(user);

    const rows = within(screen.getByRole("table")).getAllByRole("row");
    expect(rows[1]).toHaveTextContent("projects/project/files/blocked.txt");
    expect(rows[2]).toHaveTextContent("projects/rehome-app/README.md");

    await user.click(
      screen.getByRole("button", { name: "保留新电脑文件（推荐）" }),
    );
    expect(api.applyRestore).not.toHaveBeenCalled();
    await user.click(
      screen.getByRole("button", { name: "应用选择并重新预览" }),
    );

    expect(await screen.findByText("结构冲突")).toBeVisible();
    expect(screen.getByRole("button", { name: "导入到 Codex" })).toBeDisabled();
  });

  it("offers the same conflict choices in English", async () => {
    const user = userEvent.setup();
    api.buildRestorePlan.mockResolvedValue({
      ...basePlan,
      conflict_count: 1,
      operations: [
        {
          ...basePlan.operations[0],
          action: "conflict",
          expected_previous_hash: "different-hash",
        },
      ],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await toggleLanguage(user);
    await user.click(screen.getByRole("button", { name: "Go to Import" }));
    await user.click(
      screen.getByRole("button", { name: "Choose migration package" }),
    );
    await screen.findByText("macOS");
    await user.click(screen.getByRole("button", { name: /^(继续|Continue)$/ }));
    await user.click(
      screen.getByRole("button", { name: "Choose project save location" }),
    );
    await user.click(screen.getByRole("button", { name: "Preview import" }));

    expect(
      await screen.findByText("Same-name files with different content: 1."),
    ).toBeVisible();
    expect(
      screen.getByRole("button", {
        name: "Keep files on this computer (recommended)",
      }),
    ).toBeVisible();
    expect(
      screen.getByRole("button", {
        name: "Use files from the migration package",
      }),
    ).toBeVisible();
  });

  it("labels preserved local plugins without blocking restore", async () => {
    const user = userEvent.setup();
    api.buildRestorePlan.mockResolvedValue({
      ...basePlan,
      operations: [
        basePlan.operations[0],
        {
          package_source:
            "codex/plugins/cache/openai-bundled/browser/1.2.3/.codex-plugin/plugin.json",
          target:
            "C:\\Users\\Me\\.codex\\plugins\\cache\\openai-bundled\\browser\\1.2.3\\.codex-plugin\\plugin.json",
          expected_previous_hash: "local-plugin-hash",
          action: "preserve",
          rollback_required: false,
        },
      ],
      conflict_count: 0,
      required_bytes: basePlan.required_bytes,
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await openReceive(user);

    await user.click(screen.getByText("查看文件变更"));
    expect(screen.getByText("保留本机")).toBeVisible();
    expect(screen.getByText("冲突 0")).toBeVisible();
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    expect(screen.getByRole("button", { name: "导入到 Codex" })).toBeEnabled();
  });

  it("disables every native picker while a location selection is pending", async () => {
    const user = userEvent.setup();
    const pending =
      deferred<Awaited<ReturnType<typeof api.selectRestoreDestinations>>>();
    api.selectRestoreDestinations.mockReturnValue(pending.promise);
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导入" }));
    await user.click(screen.getByRole("button", { name: "选择迁移包" }));
    await screen.findByText("macOS");
    await user.click(screen.getByRole("button", { name: /^(继续|Continue)$/ }));

    await user.click(screen.getByRole("button", { name: "选择项目保存位置" }));

    expect(screen.getByRole("button", { name: "返回" })).toBeDisabled();
    expect(
      screen.getByRole("button", { name: "选择项目保存位置" }),
    ).toBeDisabled();
    pending.resolve(null);
  });

  it("ignores a stale location selection that resolves after a newer request", async () => {
    const user = userEvent.setup();
    const first =
      deferred<Awaited<ReturnType<typeof api.selectRestoreDestinations>>>();
    const second =
      deferred<Awaited<ReturnType<typeof api.selectRestoreDestinations>>>();
    api.selectRestoreDestinations
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导入" }));
    await user.click(screen.getByRole("button", { name: "选择迁移包" }));
    await screen.findByText("macOS");
    await user.click(screen.getByRole("button", { name: /^(继续|Continue)$/ }));
    const picker = screen.getByRole("button", { name: "选择项目保存位置" });

    act(() => {
      picker.click();
      picker.click();
    });
    expect(api.selectRestoreDestinations).toHaveBeenCalledTimes(2);
    await act(async () => {
      second.resolve({
        selection_id: "14141414-1414-4141-8141-141414141414",
        target_codex_home: inventory.codex_home,
        projects_root: "C:\\Newest Projects",
        backup_root: "C:\\Newest Backups",
      });
      await second.promise;
    });
    await act(async () => {
      first.resolve({
        selection_id: "15151515-1515-4151-8151-151515151515",
        target_codex_home: inventory.codex_home,
        projects_root: "C:\\Stale Projects",
        backup_root: "C:\\Stale Backups",
      });
      await first.promise;
    });

    expect(screen.getByText("C:\\Newest Projects")).toBeInTheDocument();
    expect(screen.queryByText("C:\\Stale Projects")).toBeNull();
  });

  it("clears restore results and confirmation when the selected location changes", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));
    expect(await screen.findByText("导入完成")).toBeInTheDocument();

    api.selectRestoreDestinations.mockResolvedValueOnce({
      selection_id: "16161616-1616-4161-8161-161616161616",
      target_codex_home: inventory.codex_home,
      projects_root: "C:\\Changed Projects",
      backup_root: "C:\\Changed Backups",
    });
    await user.click(screen.getByRole("button", { name: "导入另一个迁移包" }));
    await user.click(screen.getByRole("button", { name: "选择迁移包" }));
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(screen.getByRole("button", { name: "选择项目保存位置" }));

    expect(screen.queryByText("导入完成")).toBeNull();
    expect(screen.queryByText("projects/rehome-app/README.md")).toBeNull();
    await user.click(screen.getByRole("button", { name: "预览导入内容" }));
    expect(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    ).not.toBeChecked();
  });

  it("lets the user skip only the identified history chain", async () => {
    const user = userEvent.setup();
    const chat = inventory.conversations[0];
    api.createPackage.mockRejectedValueOnce({ code: "package_invalid", reason: "history_chain_invalid", affected_chat_id: chat.task_id, message: "chain failed" });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    await user.click(await screen.findByRole("button", { name: "取消选择「Desktop workflow」" }));
    expect(api.createPackage).toHaveBeenCalledTimes(1);
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    expect(api.createPackage.mock.calls[1][0].conversation_ids).toEqual(inventory.conversations.slice(1).map(c => c.task_id));
  });

  it("retains the inspected package when only the destination expires", async () => {
    const user = userEvent.setup();
    api.buildRestorePlan.mockRejectedValueOnce({ code:"restore_failed", reason:"location_selection_lost", message:"expired" });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    for (const name of ["前往导入", "选择迁移包", "继续", "选择项目保存位置", "预览导入内容", "重新选择保存位置"]) {
      await user.click(await screen.findByRole("button", { name }));
    }
    expect(api.inspectPackage).toHaveBeenCalledTimes(1);
    expect(api.selectRestoreDestinations).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "预览导入内容" })).toBeEnabled();
    expect(api.applyRestore).not.toHaveBeenCalled();
  });

  it("offers another copy when archive verification fails", async () => {
    const user = userEvent.setup();
    api.inspectPackage.mockRejectedValueOnce({ code:"checksum_mismatch", reason:"checksum_mismatch", message:"private-path" });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往导入" }));
    await user.click(screen.getByRole("button", { name: "选择迁移包" }));
    expect(await screen.findByText(/迁移包校验未通过/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "重新选择迁移包" }));
    expect(await screen.findByText("文件完整性校验通过")).toBeVisible();
    expect(api.applyRestore).not.toHaveBeenCalled();
  });

  it("discards an expired selection and never applies a stale plan", async () => {
    const user = userEvent.setup();
    api.buildRestorePlan.mockRejectedValueOnce({code:"package_invalid", reason:"package_selection_lost", message:"expired"});
    render(<App />);
    await screen.findByText(inventory.codex_home);
    for (const name of ["前往导入", "选择迁移包", "继续", "选择项目保存位置", "预览导入内容"]) {
      await user.click(await screen.findByRole("button", { name }));
    }
    api.inspectPackage.mockResolvedValueOnce(null);
    await user.click(await screen.findByRole("button", { name: "重新选择迁移包" }));
    expect(api.inspectPackage).toHaveBeenCalledTimes(2);
    expect(screen.getByRole("button", { name: "继续" })).toBeDisabled();
    expect(api.applyRestore).not.toHaveBeenCalled();
  });

  it("requires a fresh preview and confirmation after a failed restore", async () => {
    const user = userEvent.setup();
    api.applyRestore.mockRejectedValueOnce({
      code: "restore_failed",
      message: "restore target escapes the planned roots",
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "restore target escapes the planned roots",
    );
    expect(screen.queryByRole("button", { name: "导入到 Codex" })).toBeNull();
    api.buildRestorePlan.mockResolvedValueOnce({
      ...basePlan,
      plan_id: "fresh-plan",
    });
    await user.click(screen.getByRole("button", { name: "预览导入内容" }));
    expect(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    ).not.toBeChecked();
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));
    expect(api.applyRestore).toHaveBeenLastCalledWith(
      "fresh-plan",
      expect.any(Object),
      expect.any(Function),
    );
  });

  it("shows restore stages including rollback while the operation is pending", async () => {
    const user = userEvent.setup();
    api.applyRestore.mockReturnValueOnce(new Promise(() => {}));
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }));
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));
    expect(await screen.findByText("正在检查迁移包并准备备份…")).toBeVisible();
    const notify = api.applyRestore.mock.lastCall![2];
    act(() => notify("applying"));
    expect(screen.getByText("正在写入文件和会话索引…")).toBeVisible();
    act(() => notify("verifying"));
    expect(screen.getByText("正在核对恢复结果和项目登记…")).toBeVisible();
    act(() => notify("rolling_back"));
    expect(screen.getByText("导入遇到问题，正在回滚…")).toBeVisible();
  });

  it("keeps conversation visibility unverified after successful project registration", async () => {
    const user = userEvent.setup();
    api.inspectPackage.mockResolvedValue({ ...preview, manifest: { ...preview.manifest,
      conversations: inventory.conversations.slice(0,1).map((chat,index) => index === 0 ? {
        ...chat, classification: { parent_task_id: "source-chat", required_source_id: "source-chat", fork_only: true,
          agent_path: null, agent_nickname: null, depth: null },
      } : chat),
    }});
    const report = restoreReportWithRegistration("registered");
    report.verification.app_registration_valid = true;
    report.verification.app_visible_ready = false;
    api.applyRestore.mockResolvedValue(report);
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));
    await screen.findByText("实际使用待确认");
    expect(screen.getByText(/如果 Codex 首次打开分叉对话时历史为空/)).toBeVisible();
    await user.click(screen.getByText("查看系统检查详情"));
    expect(screen.getByText("对话可见性待确认")).toBeVisible();
    expect(
      screen.getByText(
        "文件和索引已导入。请重启 Codex，打开原对话并继续发送一条消息，确认可以使用。",
      ),
    ).toBeInTheDocument();
    expect(
      screen.queryByText("项目文件已导入，需要在 Codex 中手动打开"),
    ).toBeNull();
  });

  it("uses the exact manual-open status when registration is incomplete", async () => {
    const user = userEvent.setup();
    api.applyRestore.mockResolvedValue({
      transaction_id: committedTransaction.transaction_id,
      package_id: preview.manifest.package_id,
      completed_at: "2026-07-23T09:05:00Z",
      restored_files: 8,
      restored_bytes: 4096,
      registrations: [
        {
          project_id: "22222222-2222-2222-2222-222222222222",
          project_path: "C:\\Restored Projects\\rehome-app",
          status: "manual_open_required",
        },
      ],
      verification: {
        package_checksum_valid: true,
        files_valid: true,
        sessions_valid: true,
        session_index_valid: true,
        sqlite_threads_valid: true,
        path_mapping_valid: true,
        forbidden_files_absent: true,
        project_files_valid: true,
        app_registration_valid: false,
        app_visible_ready: false,
      },
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);

    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));

    expect(
      await screen.findByText("项目文件已导入，需要在 Codex 中手动打开"),
    ).toBeInTheDocument();
  });

  it("shows invocation failure returned while opening a restored project", async () => {
    const user = userEvent.setup();
    api.applyRestore.mockResolvedValue(
      restoreReportWithRegistration("manual_open_required"),
    );
    api.openRestoredThread.mockResolvedValue({
      invocation_failed: { message: "Codex 命令调用失败" },
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));

    await user.click(screen.getByRole("button", { name: "在 Codex 中打开" }));

    expect(await screen.findByText("Codex 命令调用失败")).toBeInTheDocument();
  });

  it("shows the initial registration command failure without requiring another click", async () => {
    const user = userEvent.setup();
    const message =
      "/Applications/ChatGPT.app/Contents/Resources/codex app: exit code 7";
    api.applyRestore.mockResolvedValue(
      restoreReportWithRegistration({ invocation_failed: { message } }),
    );
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(api.openRestoredThread).not.toHaveBeenCalled();
  });

  it("shows the exact manual status returned while opening a restored project", async () => {
    const user = userEvent.setup();
    api.applyRestore.mockResolvedValue(
      restoreReportWithRegistration("manual_open_required"),
    );
    api.openRestoredThread.mockResolvedValue("manual_open_required");
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));

    await user.click(screen.getByRole("button", { name: "在 Codex 中打开" }));

    expect(
      await screen.findAllByText("项目文件已导入，需要在 Codex 中手动打开"),
    ).toHaveLength(2);
  });

  it("shows caught errors while opening a restored project", async () => {
    const user = userEvent.setup();
    api.applyRestore.mockResolvedValue(
      restoreReportWithRegistration("manual_open_required"),
    );
    api.openRestoredThread.mockRejectedValue({ message: "无法调用 Codex" });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await openReceive(user);
    await user.click(
      screen.getByRole("checkbox", { name: "确认已保存当前 Codex 工作" }),
    );
    await user.click(screen.getByRole("button", { name: "导入到 Codex" }));

    await user.click(screen.getByRole("button", { name: "在 Codex 中打开" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "无法调用 Codex",
    );
  });

  it("only enables rollback for committed transactions", async () => {
    const user = userEvent.setup();
    api.listTransactions.mockResolvedValue({
      transactions: [
        committedTransaction,
        {
          ...committedTransaction,
          transaction_id: "99999999-9999-9999-9999-999999999999",
          status: "rolled_back",
        },
      ],
      warnings: [],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往迁移记录" }));

    const committedRow = await screen.findByTestId(
      `transaction-${committedTransaction.transaction_id}`,
    );
    const rolledBackRow = screen.getByTestId(
      "transaction-99999999-9999-9999-9999-999999999999",
    );
    expect(
      within(committedRow).getByRole("button", { name: "回滚此事务" }),
    ).toBeEnabled();
    expect(
      within(rolledBackRow).getByRole("button", { name: "回滚此事务" }),
    ).toBeDisabled();
  });

  it("offers a distinct recovery action for incomplete and failed rollbacks", async () => {
    const user = userEvent.setup();
    const prepared = {
      ...committedTransaction,
      transaction_id: "99999999-9999-4999-8999-999999999999",
      status: "prepared",
    };
    api.listTransactions.mockResolvedValue({
      transactions: [prepared],
      warnings: [],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往迁移记录" }));

    const resume = await screen.findByRole("button", { name: "继续回滚事务" });
    expect(resume).toBeEnabled();
    await user.click(resume);
    expect(api.rollbackTransaction).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "确认撤销" }));

    expect(api.rollbackTransaction).toHaveBeenCalledWith(
      prepared.transaction_id,
      "resume",
    );
  });

  it("shows history reveal errors", async () => {
    const user = userEvent.setup();
    api.listTransactions.mockResolvedValue({
      transactions: [committedTransaction],
      warnings: [],
    });
    api.openPath.mockRejectedValue({ message: "无法显示备份" });
    render(<App />);
    await screen.findByText(inventory.codex_home);
    await user.click(screen.getByRole("button", { name: "前往迁移记录" }));

    await user.click(await screen.findByRole("button", { name: "显示备份" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("无法显示备份");
  });

  it("summarizes unreadable legacy migration records and keeps details available", async () => {
    const user = userEvent.setup();
    api.listTransactions.mockResolvedValue({
      transactions: [committedTransaction],
      warnings: [
        "skipped transaction journal old-a.json: backup root cannot be resolved",
        "skipped transaction journal old-b.json: backup root cannot be resolved",
      ],
    });
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往迁移记录" }));

    const summary = await screen.findByText(
      "有 2 条旧迁移记录无法读取，已安全跳过。",
    );
    expect(summary).toBeVisible();
    expect(screen.getByText(/old-a\.json/)).not.toBeVisible();

    await user.click(summary);

    expect(screen.getByText(/old-a\.json/)).toBeVisible();
    expect(screen.getByText(/old-b\.json/)).toBeVisible();
  });

  it("moves focus to the page heading after navigation", async () => {
    const user = userEvent.setup();
    render(<App />);
    await screen.findByText(inventory.codex_home);

    await user.click(screen.getByRole("button", { name: "前往迁移记录" }));

    const heading = screen.getByRole("heading", { name: "迁移记录" });
    expect(heading).toHaveAttribute("tabindex", "-1");
    expect(heading).toHaveFocus();
  });
});

function restoreReportWithRegistration(status: "manual_open_required") {
  return {
    transaction_id: committedTransaction.transaction_id,
    package_id: preview.manifest.package_id,
    completed_at: "2026-07-23T09:05:00Z",
    restored_files: 8,
    restored_bytes: 4096,
    registrations: [
      {
        project_id: "22222222-2222-2222-2222-222222222222",
        project_path: "C:\\Restored Projects\\rehome-app",
        status,
      },
    ],
    verification: {
      package_checksum_valid: true,
      files_valid: true,
      sessions_valid: true,
      session_index_valid: true,
      sqlite_threads_valid: true,
      path_mapping_valid: true,
      forbidden_files_absent: true,
      project_files_valid: true,
      app_registration_valid: false,
      app_visible_ready: false,
    },
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}
