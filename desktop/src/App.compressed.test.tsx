import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "./App";
import { inventory } from "./test/fixtures";

const api = vi.hoisted(() => ({
  discoverCodex: vi.fn(), listTransactions: vi.fn(), createPackage: vi.fn(),
  applyRestore: vi.fn(), buildRestorePlan: vi.fn(), inspectPackage: vi.fn(),
  openPath: vi.fn(), openRestoredThread: vi.fn(), rollbackTransaction: vi.fn(),
  selectRestoreDestinations: vi.fn(), prepareSupport: vi.fn(),
  copySupportText: vi.fn(), openSupportIssue: vi.fn(),
}));
vi.mock("./lib/api", () => api);
vi.mock("./lib/updater", () => ({
  checkForUpdates: vi.fn().mockResolvedValue({ status: "current", currentVersion: "0.1.33" }),
  installCheckedUpdate: vi.fn(),
}));
beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  api.discoverCodex.mockResolvedValue(inventory);
  api.listTransactions.mockResolvedValue({ transactions: [], warnings: [] });
});

const compressed = {
  ...inventory.conversations[0],
  task_id: "12121212-1212-4121-8121-121212121212",
  title: "Compressed old chat",
  archive_path: "codex/sessions/old.jsonl.zst",
};

describe("Compressed rollout recognition", () => {
  it("requires reviewing and explicitly selecting fork ancestors before export", async () => {
    const user = userEvent.setup();
    const parent = { ...inventory.conversations[0], title: "Private source chat" };
    const child = { ...compressed, title: "Fork only", classification: {
      parent_task_id: parent.task_id, required_source_id: parent.task_id,
      agent_path: null, agent_nickname: null, depth: null,
    }};
    api.discoverCodex.mockResolvedValue({ ...inventory, conversations: [parent, child], unsupported_conversation_paths: [] });
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("button", { name: "展开项目 rehome-app" }));
    await user.click(screen.getByRole("checkbox", { name: "选择对话 Fork only" }));
    expect(screen.getByRole("checkbox", { name: "选择对话 Private source chat" })).not.toBeChecked();
    expect(screen.getByRole("button", { name: "继续" })).toBeDisabled();
    expect(api.createPackage).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "勾选这些原对话" }));
    expect(screen.getByRole("checkbox", { name: "选择对话 Private source chat" })).toBeChecked();
    expect(screen.queryByRole("link", { name: "查看原因" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "继续" })).not.toHaveAttribute("aria-describedby");
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    expect(api.createPackage.mock.calls[0][0].conversation_ids).toEqual([child.task_id, parent.task_id]);
  });

  it("keeps missing fork ancestors blocked and explains recovery in English", async () => {
    localStorage.setItem("rehome.locale", "en");
    api.discoverCodex.mockResolvedValue({ ...inventory, conversations: [{
      ...inventory.conversations[0], classification: {
        parent_task_id: compressed.task_id, required_source_id: compressed.task_id,
        agent_path: null, agent_nickname: null, depth: null,
      },
    }] });
    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "Go to Export" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "Select all migration content" }));
    expect(screen.getByText(/Source history not found/)).toBeVisible();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Select these source chats" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toHaveAccessibleDescription(
      "1 source chat still needed. Review the dependency details. View reason",
    );
    expect(screen.getByRole("link", { name: "View reason" })).toHaveAttribute("href", "#export-source-dependencies");
  });

  it("distinguishes a history rollout ID from a missing source chat", async () => {
    localStorage.setItem("rehome.locale", "en");
    const child = inventory.conversations[0];
    const sourcePath = `C:\\Codex\\sessions\\rollout-2026-11-13T10-00-00-${child.task_id}_${compressed.task_id}.jsonl.zst`;
    api.discoverCodex.mockResolvedValue({
      ...inventory,
      conversation_paths: [sourcePath],
      conversations: [{
        ...child,
        classification: {
          parent_task_id: null, required_source_id: compressed.task_id,
          agent_path: null, agent_nickname: null, depth: null,
        },
      }],
    });
    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "Go to Export" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "Select all migration content" }));
    expect(screen.getByText(/Matching history file found/)).toBeVisible();
    expect(screen.queryByText(/Source history not found/)).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    expect(api.createPackage).not.toHaveBeenCalled();
  });

  it("blocks cyclic fork dependencies even if every chat is selected", async () => {
    const first = inventory.conversations[0];
    const second = { ...compressed, archive_path: "codex/sessions/fork.jsonl" };
    const classification = (id: string) => ({ parent_task_id: id, required_source_id: id,
      agent_path: null, agent_nickname: null, depth: null });
    api.discoverCodex.mockResolvedValue({ ...inventory, conversations: [
      { ...first, classification: classification(second.task_id) },
      { ...second, classification: classification(first.task_id) },
    ] });
    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "前往导出" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    expect(screen.getByText("对话依赖形成循环，请保留源文件并联系支持。")).toBeVisible();
    expect(screen.getByText(`${first.task_id} → ${second.task_id} → ${first.task_id}`)).toBeVisible();
    expect(screen.getByRole("button", { name: "继续" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "继续" })).toHaveAccessibleDescription(
      "对话依赖形成循环，暂时无法导出。 查看原因",
    );
  });

  it("explains distinct missing ancestors next to Continue for a large selected project", async () => {
    localStorage.setItem("rehome.locale", "en");
    const chats = Array.from({ length: 67 }, (_, index) => ({
      ...inventory.conversations[0], task_id: `chat-${index}`, title: `Selected chat ${index}`,
      classification: index < 2 ? {
        parent_task_id: `missing-${index}`, required_source_id: `missing-${index}`, fork_only: true,
        agent_path: null, agent_nickname: null, depth: null,
      } : null,
    }));
    api.discoverCodex.mockResolvedValue({ ...inventory, conversations: chats });
    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "Go to Export" }));
    await userEvent.click(screen.getByRole("checkbox", { name: "Select all migration content" }));
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Continue" })).toHaveAccessibleDescription(
      "2 source chats still needed. Review the dependency details. View reason",
    );
    expect(screen.getByRole("status", { name: "Source chats needed for this migration" }))
      .toHaveAttribute("id", "export-source-dependencies");
    expect(api.createPackage).not.toHaveBeenCalled();
  });
  it("excludes compressed chats from project, recommended and bulk selection", async () => {
    const user = userEvent.setup();
    api.discoverCodex.mockResolvedValue({
      ...inventory, conversations: [inventory.conversations[0], compressed],
      unsupported_conversation_paths: ["C:/synthetic/sessions/old.jsonl.zst"],
    });
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "前往导出" }));
    expect(screen.getByText(/有 1 个压缩会话文件无法读取/)).toBeVisible();
    await user.click(screen.getByRole("checkbox", { name: "选择项目 rehome-app" }));
    const compressedBox = screen.getByRole("checkbox", { name: "选择对话 Compressed old chat" });
    expect(compressedBox).toBeDisabled();
    expect(compressedBox).not.toBeChecked();
    await user.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    expect(screen.getByRole("checkbox", { name: "全选迁移内容" })).toBeChecked();
    await user.click(screen.getByRole("button", { name: "只选主对话" }));
    expect(compressedBox).not.toBeChecked();
    await user.click(screen.getByRole("button", { name: "继续" }));
    expect(screen.getByText(/有 1 个压缩会话文件无法读取/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    expect(api.createPackage.mock.calls[0][0].conversation_ids)
      .toEqual([inventory.conversations[0].task_id]);
  });

  it("explains compressed-only and unidentified files in English without enabling export", async () => {
    const user = userEvent.setup();
    api.discoverCodex.mockResolvedValue({
      ...inventory, projects: [], conversations: [{ ...compressed, project_id: null }],
      skills: [], plugins: [], generated_images: [],
      unsupported_conversation_paths: ["C:/synthetic/sessions/old.jsonl.zst", "C:/unidentified.jsonl.zst"],
    });
    localStorage.setItem("rehome.locale", "en");
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "Go to Export" }));
    expect(screen.getByText(/Cannot read 2 compressed chat files/)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Expand project Conversations without a project" }));
    expect(screen.getByRole("checkbox", { name: "Select conversation Compressed old chat" }))
      .toBeDisabled();
    expect(screen.getByRole("checkbox", { name: "Select all migration content" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
  });

  it("uses a singular English notice and derives recognition from older inventory shapes", async () => {
    api.discoverCodex.mockResolvedValue({
      ...inventory, conversations: [compressed],
    });
    localStorage.setItem("rehome.locale", "en");
    render(<App />);
    await userEvent.click(await screen.findByRole("button", { name: "Go to Export" }));
    expect(screen.getByText(/Cannot read 1 compressed chat file;/)).toBeVisible();
  });

  it("includes readable compressed chats in recommended and bulk export", async () => {
    const user = userEvent.setup();
    api.discoverCodex.mockResolvedValue({ ...inventory,
      conversations: [inventory.conversations[0], compressed], unsupported_conversation_paths: [],
    });
    render(<App />);
    await user.click(await screen.findByRole("button", { name: "前往导出" }));
    await user.click(screen.getByRole("checkbox", { name: "选择项目 rehome-app" }));
    const box = screen.getByRole("checkbox", { name: "选择对话 Compressed old chat" });
    expect(box).toBeEnabled();
    expect(box).toBeChecked();
    await user.click(screen.getByRole("button", { name: "只选主对话" }));
    expect(box).toBeChecked();
    await user.click(screen.getByRole("checkbox", { name: "全选迁移内容" }));
    expect(box).toBeChecked();
    await user.click(screen.getByRole("button", { name: "继续" }));
    await user.click(screen.getByRole("button", { name: "选择保存位置并创建" }));
    expect(api.createPackage.mock.calls[0][0].conversation_ids)
      .toEqual([inventory.conversations[0].task_id, compressed.task_id]);
  });
});
