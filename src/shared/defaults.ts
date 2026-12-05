import type { WorkspaceData } from './types'

const DAY = 24 * 60 * 60 * 1000

/**
 * First-run content. It gives every feature a friendly place to start from
 * and can be edited or removed freely by the user.
 */
export function createDefaultWorkspace(now = Date.now()): WorkspaceData {
  const iso = (offsetMs: number): string => new Date(now - offsetMs).toISOString()

  return {
    version: 1,
    todos: [
      {
        id: 'seed-todo-focus',
        title: '整理今天最重要的三件事',
        done: false,
        priority: 'P0',
        createdAt: iso(DAY * 0.1),
        completedAt: null
      },
      {
        id: 'seed-todo-links',
        title: '把常看的网站收进快捷链接',
        done: false,
        priority: 'P1',
        createdAt: iso(DAY * 0.2),
        completedAt: null
      },
      {
        id: 'seed-todo-note',
        title: '打开 Markdown 笔记，写下第一个想法',
        done: false,
        priority: 'P2',
        createdAt: iso(DAY * 0.3),
        completedAt: null
      },
      {
        id: 'seed-todo-tour',
        title: '逛一逛栖木的每个角落',
        done: true,
        priority: 'P3',
        createdAt: iso(DAY * 0.8),
        completedAt: iso(DAY * 0.4)
      }
    ],
    links: [
      {
        id: 'seed-link-github',
        title: 'GitHub',
        url: 'https://github.com',
        browserId: null,
        groupId: null,
        createdAt: iso(DAY * 2)
      },
      {
        id: 'seed-link-deepseek',
        title: 'DeepSeek',
        url: 'https://chat.deepseek.com',
        browserId: null,
        groupId: null,
        createdAt: iso(DAY * 2)
      },
      {
        id: 'seed-link-figma',
        title: 'Figma',
        url: 'https://www.figma.com',
        browserId: null,
        groupId: null,
        createdAt: iso(DAY * 2)
      },
      {
        id: 'seed-link-mdn',
        title: 'MDN Web Docs',
        url: 'https://developer.mozilla.org',
        browserId: null,
        groupId: null,
        createdAt: iso(DAY * 2)
      }
    ],
    linkGroups: []
  }
}

export const EMPTY_WORKSPACE: WorkspaceData = {
  version: 1,
  todos: [],
  links: [],
  linkGroups: []
}

