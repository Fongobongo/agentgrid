import { describe, it, expect } from 'vitest';
import { buildAssemblyBody } from './components/Assembly';

describe('buildAssemblyBody', () => {
  const base = {
    goal: 'build a blog',
    adapter: '',
    repository: '',
    autoApprove: false,
    githubPush: false,
    githubRepo: '',
    githubIssue: '',
    githubCreate: false,
    frontAdapter: '',
    frontModel: '',
    brainAdapter: '',
    brainModel: '',
    watchdogAfter: 2,
    postMergeReview: false,
    monitorInterval: 0,
  };

  it('sends the goal + watchdog/monitor defaults', () => {
    expect(buildAssemblyBody(base)).toEqual({
      goal: 'build a blog',
      watchdog_after: 2,
      monitor_interval_secs: 0,
    });
  });

  it('passes autopilot + publish flags through', () => {
    const b = buildAssemblyBody({
      ...base,
      adapter: 'claude',
      repository: 'demo',
      autoApprove: true,
      githubPush: true,
      githubRepo: 'acme/blog',
      githubIssue: '7',
      githubCreate: true,
      frontAdapter: 'opencode',
      frontModel: 'anthropic/claude-haiku',
      brainAdapter: 'opencode',
      brainModel: 'openai/gpt-5',
      watchdogAfter: 3,
      postMergeReview: true,
      monitorInterval: 45,
    });
    expect(b).toEqual({
      goal: 'build a blog',
      adapter: 'claude',
      repository: 'demo',
      auto_approve_plan: true,
      github_push: true,
      github_repo: 'acme/blog',
      github_issue: 7,
      github_create: true,
      front_adapter: 'opencode',
      front_model: 'anthropic/claude-haiku',
      brain_adapter: 'opencode',
      brain_model: 'openai/gpt-5',
      watchdog_after: 3,
      post_merge_review: true,
      monitor_interval_secs: 45,
    });
  });

  it('drops blank optionals', () => {
    const b = buildAssemblyBody({ ...base, adapter: '  ', githubRepo: ' ' });
    expect(b).toEqual({
      goal: 'build a blog',
      watchdog_after: 2,
      monitor_interval_secs: 0,
    });
  });
});
