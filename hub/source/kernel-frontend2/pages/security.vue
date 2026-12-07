<template>
  <div>
    <div class="page-head">
      <div>
        <h1>脆弱性</h1>
        <div class="sub">
          コンテナーイメージの検査結果
          <template v-if="lastAt"> / 取得 {{ fmtJst(lastAt) }}</template>
        </div>
      </div>
      <button class="quiet" :disabled="loading" @click="reloadAll">
        {{ loading ? "取得中" : "再読み込み" }}
      </button>
    </div>

    <div v-if="error" class="note ng">{{ error }}</div>

    <section class="section">
      <div class="segmented">
        <button :class="{ on: tab === 'image' }" @click="tab = 'image'">
          コンテナーイメージ (ハブ)
        </button>
        <button :class="{ on: tab === 'cluster' }" @click="tab = 'cluster'">
          クラスター別検査
        </button>
      </div>
    </section>

    <section v-if="tab === 'image'" class="section">
      <h2 style="margin-bottom: 8px">ハブ ({{ HUB_CLUSTER }}) のコンテナーイメージ検査の予定</h2>
      <p class="section-note" style="margin-top: 0">
        このタブの検査は、 ハブのクラスター ({{ HUB_CLUSTER }}) の CronJob vuln-scanner で自動で動きます。
        時刻はすべて日本時間です。 クラスター別検査の予定は、 そのタブに出しています。
      </p>
      <div v-if="scanner.error" class="note ng small">
        状況を取れませんでした: {{ scanner.error }}
      </div>
      <div v-else-if="!scanner.ok" class="muted small">読み込み中…</div>
      <div v-else class="card">
        <table>
          <tbody>
            <tr>
              <th style="width: 120px">予定</th>
              <td>
                {{ scanner.cronjob.scheduleHuman || scanner.cronjob.schedule || "未設定" }}
                <span
                  v-if="scanner.cronjob.suspend"
                  class="tag ng"
                  style="margin-left: 8px"
                >一時停止中</span>
              </td>
            </tr>
            <tr>
              <th>いま</th>
              <td>
                <template v-if="scanner.running">
                  <span class="tag run">実行中</span>
                  <span
                    v-for="j in scannerRunningJobs"
                    :key="j.name"
                    class="muted small"
                    style="margin-left: 8px"
                  >
                    {{ j.name }} / 開始 {{ fmtJst(parseUtc(j.startTime || "")) }}
                    (経過 {{ fmtElapsed(j.elapsedSeconds) }})
                  </span>
                </template>
                <template v-else>
                  <span class="tag idle">未実行</span>
                </template>
              </td>
            </tr>
            <tr>
              <th>前回</th>
              <td v-if="scannerLastJob">
                {{ fmtJst(parseUtc(scannerLastJob.startTime || "")) }}
                <span
                  class="tag"
                  :class="scannerLastJob.status === '成功' ? 'ok' : 'ng'"
                  style="margin-left: 8px"
                >{{ scannerLastJob.status }}</span>
                <span
                  v-if="scannerLastJob.elapsedSeconds != null"
                  class="muted small"
                  style="margin-left: 8px"
                >所要 {{ fmtElapsed(scannerLastJob.elapsedSeconds) }}</span>
              </td>
              <td v-else class="muted small">記録なし</td>
            </tr>
            <tr>
              <th>次回</th>
              <td v-if="scanner.cronjob.suspend" class="muted small">
                一時停止中のため走りません
              </td>
              <td v-else-if="scanner.cronjob.nextScheduleTime">
                {{ fmtJst(parseUtc(scanner.cronjob.nextScheduleTime)) }}
              </td>
              <td v-else class="muted small">予定を計算できません</td>
            </tr>
          </tbody>
        </table>
      </div>

      <div v-if="canWrite && scanner.ok" class="card" style="margin-top: 12px">
        <div class="row" style="gap: 12px; align-items: center; flex-wrap: wrap">
          <button
            :disabled="runBusy || scanner.running"
            @click="runNow"
          >
            {{ runBusy ? "作成中…" : "今すぐ実行" }}
          </button>
          <button class="quiet" @click="showScheduleForm = !showScheduleForm">
            {{ showScheduleForm ? "予定を変える (閉じる)" : "予定を変える" }}
          </button>
          <span v-if="scanner.running" class="muted small">
            実行中のため「今すぐ実行」は押せません。
          </span>
        </div>
        <p
          v-if="runMessage"
          class="note small"
          :class="runOk ? 'ok' : 'ng'"
          style="margin-top: 8px"
        >{{ runMessage }}</p>

        <div
          v-if="showScheduleForm"
          style="margin-top: 12px; padding-top: 12px; border-top: 1px solid var(--line, #ddd)"
        >
          <div class="field" style="margin-bottom: 8px">
            <label>予定のパターン</label>
            <select v-model="schedulePreset">
              <option value="daily">毎日</option>
              <option value="weekly">毎週 (曜日を選ぶ)</option>
              <option value="custom">カスタム (cron 式)</option>
            </select>
          </div>
          <div v-if="schedulePreset === 'weekly'" class="field" style="margin-bottom: 8px">
            <label>曜日 (日本時間)</label>
            <select v-model="scheduleDow">
              <option value="0">日曜</option>
              <option value="1">月曜</option>
              <option value="2">火曜</option>
              <option value="3">水曜</option>
              <option value="4">木曜</option>
              <option value="5">金曜</option>
              <option value="6">土曜</option>
            </select>
          </div>
          <div v-if="schedulePreset !== 'custom'" class="field" style="margin-bottom: 8px">
            <label>時刻 (日本時間、HH:MM)</label>
            <input
              v-model="scheduleTime"
              type="text"
              placeholder="20:00"
              style="width: 120px"
            />
            <span class="muted small" style="margin-left: 8px">
              例: 05:00
            </span>
          </div>
          <div v-if="schedulePreset === 'custom'" class="field" style="margin-bottom: 8px">
            <label>cron 式 (日本時間)</label>
            <input
              v-model="scheduleCron"
              type="text"
              placeholder="0 20 * * *"
              style="width: 200px"
            />
          </div>
          <div class="muted small" style="margin: 8px 0">
            反映する cron 式:
            <strong v-if="scheduleCronPreview">{{ scheduleCronPreview }}</strong>
            <span v-else class="muted">(組み立てられません)</span>
          </div>
          <p class="muted small" style="margin: 0 0 8px">
            変更は GitOps 経路 (GitHub 書き換え + Fleet polling) で反映します。
            commit 後、CronJob の schedule に効くまで数分かかります。
          </p>
          <button @click="applySchedule" :disabled="scheduleBusy || !scheduleCronPreview">
            {{ scheduleBusy ? "反映中…" : "反映する" }}
          </button>
          <p
            v-if="scheduleMessage"
            class="note small"
            :class="scheduleOk ? 'ok' : 'ng'"
            style="margin-top: 8px"
          >{{ scheduleMessage }}</p>
        </div>
      </div>
    </section>

    <template v-if="tab === 'image'">
      <h2 style="margin-bottom: 8px">まず直すもの</h2>
      <p class="section-note" style="margin-top: 0">
        外部から到達できる経路にあるイメージに限った、固有の CVE の数です。
        手を打つ順番はここから決めます。クラスターの中だけで動くイメージの
        指摘は、下の「クラスター全体」に入ります。
      </p>
      <div v-if="!exposureUsable" class="note ng small">
        到達経路を調べられませんでした: {{ exposureError }}
        外部到達の件数は出せません。下の「クラスター全体」で判断してください。
      </div>
      <div v-else class="metrics">
        <div class="metric" v-for="s in TOP_SEVERITIES" :key="'ex' + s.key">
          <div class="label">{{ s.label }}</div>
          <div class="value">
            <template v-if="latestFull && expStats[latestFull.scanId]">
              {{ expStat(latestFull.scanId, s.key).cve }}
            </template>
            <span v-else class="muted">…</span>
          </div>
          <div class="muted small">外部到達の固有 CVE</div>
        </div>
      </div>

      <h2 style="margin: 16px 0 8px">クラスター全体</h2>
      <div class="metrics">
        <div class="metric">
          <div class="label">検査回数</div>
          <div class="value">{{ scans.length }}</div>
        </div>
        <div class="metric" v-for="s in SEVERITIES" :key="s.key">
          <div class="label">{{ s.label }}</div>
          <div class="value">
            <template v-if="latestCve[s.key] !== undefined">
              {{ latestCve[s.key] }}
            </template>
            <span v-else class="muted">…</span>
          </div>
          <div class="muted small">
            固有の CVE / 検出 {{ latestSeverity[s.key] || 0 }} 箇所
          </div>
        </div>
      </div>

      <div v-if="latestFull" class="muted small" style="margin-top: 8px">
        上の件数は<strong>全体を調べた最新の検査</strong>
        ({{ fmtJst(parseUtc(latestFull.startedAt)) }}) の値です。
        イメージを直したあとに流す「対象を絞った検査」は、クラスター全体の
        数字ではないので、ここには入れていません。
      </div>
      <div v-else class="note ng small" style="margin-top: 8px">
        全体を調べた検査の記録がありません。上の件数は空になります。
      </div>

      <div class="note info small" style="margin-top: 12px">
        件数は<strong>固有の脆弱性 (CVE) の数</strong>です。検査の記録は
        「Pod・コンテナー・イメージ・パッケージ・CVE」の組で 1 行なので、
        同じ CVE が複数の Pod やコンテナーに分かれて何行にもなります。
        同じイメージが多数の Pod で動いていると行数だけが膨らむため、
        行数は対応すべき量を表しません。直す単位は CVE とイメージです。
        検出箇所の数は参考として添えています。
      </div>

      <div class="card" style="margin-top: 12px">
        <strong class="small">深刻度の見かた</strong>
        <div class="legend">
          <span v-for="s in SEVERITIES" :key="s.key">
            <span class="tag" :class="sevClass(s.key)">{{ s.label }}</span>
            <span class="muted small">CVSS {{ s.cvss }} / {{ s.note }}</span>
          </span>
        </div>
        <div class="muted small" style="margin-top: 8px">
          深刻度は Trivy が付けた値をそのまま使っています。CVSS は共通脆弱性
          評価システムの基本値で、数字が大きいほど影響が重いという意味です。
        </div>
        <div class="note info small" style="margin-top: 8px">
          深刻度は脆弱性そのものの評価で、<strong>その経路に外部から
          到達できるかどうかは含みません</strong>。インターネットに出ていない
          コンテナーの中の緊急と、公開している入口の緊急は、同じ「緊急」と
          表示されます。実際の危険度は、到達経路 (公開しているか、認証が
          あるか、該当機能を使っているか) と併せて判断してください。
          到達経路は、公開している入口 (Ingress) とノードのポートが開いている
          Service から機械的に求め、各検査の先頭に「外部から到達できる経路の
          指摘」として分けて出しています。
        </div>
        <div class="muted small" style="margin-top: 8px">
          外部から到達できるイメージ: {{ exposedImages.length }} 件
          <template v-if="exposureError"> (調べられませんでした)</template>
        </div>
      </div>

      <section class="section">
        <h2>検査の履歴</h2>

        <div class="card">
          <div class="row">
            <div class="field" style="min-width: 200px">
              <label>深刻度で絞る</label>
              <select v-model="sevFilter">
                <option value="">すべて</option>
                <option v-for="s in SEVERITIES" :key="s.key" :value="s.key">
                  {{ s.label }} だけ
                </option>
                <option value="critical+high">緊急と重要だけ</option>
              </select>
            </div>
            <span class="spacer" />
            <span class="muted small">明細の表示に効きます。</span>
          </div>
        </div>

        <div v-if="scans.length === 0 && !loading" class="card muted">
          検査の記録がありません。
        </div>

        <details
          v-for="(s, idx) in scans"
          :key="s.scanId"
          class="fold"
          :open="idx === 0"
          @toggle="onOpenScan(s.scanId, $event)"
        >
          <summary>
            <span class="tag" :class="headClass(s)">{{ headLabel(s) }}</span>
            <span
              v-if="isTargeted(s)"
              class="tag run"
              :title="'対象: ' + s.patterns.join(', ')"
            >
              対象を絞った検査
            </span>
            <span
              v-if="s.status === 'partial' || s.status === 'failed'"
              class="tag idle"
            >
              {{ s.status === "partial" ? "一部のイメージで失敗" : "失敗" }}
            </span>
            <strong>{{ s.target || s.scanId }}</strong>
            <span class="spacer" />
            <span class="muted small">{{ fmtJst(parseUtc(s.startedAt)) }}</span>
            <span class="muted small mono">{{ headCounts(s) }}</span>
          </summary>

          <div class="body">
            <table>
              <tbody>
                <tr>
                  <th style="width: 150px">検査 ID</th>
                  <td class="mono small">{{ s.scanId }}</td>
                </tr>
                <tr v-if="s.target">
                  <th>対象</th>
                  <td class="mono small">{{ s.target }}</td>
                </tr>
                <tr v-if="s.module">
                  <th>モジュール</th>
                  <td>{{ s.module }}</td>
                </tr>
                <tr>
                  <th>開始</th>
                  <td>{{ fmtJst(parseUtc(s.startedAt)) }}</td>
                </tr>
                <tr v-if="s.status">
                  <th>状態</th>
                  <td>{{ s.status }}</td>
                </tr>
                <tr>
                  <th>範囲</th>
                  <td>
                    <template v-if="isTargeted(s)">
                      対象を絞った検査 ({{ joinList(s.patterns) }} を含む
                      イメージだけ)。この検査の数字はクラスター全体の数字では
                      ありません。
                    </template>
                    <template v-else>クラスターの全イメージ</template>
                  </td>
                </tr>
              </tbody>
            </table>

            <h3 style="margin: 16px 0 8px">
              外部から到達できる経路の指摘 ({{ exposedSeverityLabel() }})
            </h3>
            <p class="section-note" style="margin-top: 0">
              公開している入口 (Ingress) やノードのポートが開いている Service が
              受けている Pod のイメージに限って、{{ exposedSeverityLabel() }}の指摘を出します。
              クラスターの中だけで動くイメージの指摘は、この下の
              「指摘の内訳」に入ります。
            </p>
            <div v-if="exposureError" class="note ng small">
              到達経路を調べられませんでした: {{ exposureError }}
              この一覧は空になります。
            </div>
            <div v-else-if="!groups[s.scanId]" class="muted small">
              読み込み中…
            </div>
            <div v-else-if="exposedCve(s.scanId).length === 0" class="note ok small">
              外部から到達できる経路に、緊急と重要の指摘はありません。
            </div>
            <div v-else class="card" style="overflow-x: auto">
              <p class="section-note" style="margin-top: 0">
                固有の CVE {{ exposedCve(s.scanId).length }} 件。
                外部に出ているイメージを含むものだけを並べています。
              </p>
              <table>
                <thead>
                  <tr>
                    <th>深刻度</th>
                    <th>脆弱性 ID</th>
                    <th>パッケージ</th>
                    <th>検出バージョン</th>
                    <th>修正バージョン</th>
                    <th>外部に出ているイメージ</th>
                    <th>概要</th>
                  </tr>
                </thead>
                <tbody>
                  <tr v-for="r in exposedCve(s.scanId)" :key="'ex' + r.id">
                    <td>
                      <span class="tag" :class="sevClass(r.severity)">
                        {{ sevLabel(r.severity) }}
                      </span>
                    </td>
                    <td class="mono small">{{ r.id }}</td>
                    <td class="mono small">{{ joinList(r.pkgs) }}</td>
                    <td class="mono small">{{ joinList(r.installed) }}</td>
                    <td class="mono small">
                      <template v-if="r.fixed.length > 0">
                        {{ joinList(r.fixed) }}
                      </template>
                      <span v-else class="muted">未提供</span>
                    </td>
                    <td class="small">
                      <div
                        v-for="img in exposedOf(r)"
                        :key="img"
                        class="mono"
                        :title="exposureWhy(img).join(' / ')"
                      >
                        {{ img }}
                        <span class="muted">
                          — {{ exposureWhy(img).join(" / ") }}
                        </span>
                      </div>
                    </td>
                    <td class="small">{{ r.title || "-" }}</td>
                  </tr>
                </tbody>
              </table>
            </div>

            <div
              v-if="exposedFailed(s).length > 0"
              class="note ng small"
              style="margin-top: 8px"
            >
              <strong>検査に失敗したイメージ</strong>が
              {{ exposedFailed(s).length }} 件あります。外部から到達できる
              経路にありますが、Trivy が解析できませんでした。
              指摘が無いのではなく、分かっていません。
              <div
                v-for="img in exposedFailed(s)"
                :key="'ef' + img"
                class="mono"
                style="margin-top: 4px"
              >
                {{ img }}
                <span class="muted">— {{ exposureWhy(img).join(" / ") }}</span>
              </div>
            </div>

            <div
              v-if="groups[s.scanId] && exposedNoRecord(s).length > 0"
              class="note info small"
              style="margin-top: 8px"
            >
              外部から到達できる経路にあるが、この検査の記録に 1 行も無い
              イメージが {{ exposedNoRecord(s).length }} 件あります。
              <template v-if="isTargeted(s)">
                この検査は対象を絞っているので、対象外のイメージがここに
                並びます。全体の状況は、上の「全体を調べた最新の検査」を
                見てください。
              </template>
              <template v-else>
                検査の対象外だったか、指摘が 0 件だったかは、この記録からは
                区別できません (指摘が 0 件なら行が作られないため)。
                検査より後に動き始めたイメージはここに入ります。
              </template>
              <div
                v-for="img in exposedNoRecord(s)"
                :key="'nr' + img"
                class="mono"
                style="margin-top: 4px"
              >
                {{ img }}
                <span class="muted">— {{ exposureWhy(img).join(" / ") }}</span>
              </div>
            </div>

            <h3 style="margin: 16px 0 8px">指摘の内訳</h3>
            <div v-if="!groups[s.scanId]" class="muted small">読み込み中…</div>
            <div v-else-if="shownSeverities(s.scanId).length === 0" class="muted small">
              <template v-if="sevFilter">
                絞り込みに当てはまる指摘はありません。
              </template>
              <template v-else>指摘はありません。</template>
            </div>
            <template v-else>
              <p class="section-note">
                対処は、そのイメージに入っているパッケージを
                「検出バージョン」から「修正バージョン」へ上げることです。
                修正バージョンが未提供のものは、上流でまだ修正が
                公開されていないので、待つか代替を検討します。
                1 行が 1 つの CVE で、同じ CVE が複数のイメージに
                入っている場合はまとめて 1 行にしています。
              </p>
              <div v-for="sev in shownSeverities(s.scanId)" :key="sev.key">
                <div class="row" style="margin-top: 12px">
                  <span class="tag" :class="sevClass(sev.key)">
                    {{ sev.label }}
                  </span>
                  <strong>{{ stat(s.scanId, sev.key).cve }} 件</strong>
                  <span class="spacer" />
                  <span class="muted small">
                    検出 {{ stat(s.scanId, sev.key).rows }} 箇所 /
                    修正バージョンが未提供
                    {{ stat(s.scanId, sev.key).nofix }} 件
                  </span>
                </div>
                <div class="card" style="overflow-x: auto">
                  <p
                    v-if="stat(s.scanId, sev.key).cve > cveRows(s.scanId, sev.key).length"
                    class="section-note"
                    style="margin-top: 0"
                  >
                    {{ stat(s.scanId, sev.key).cve }} 件のうち、影響範囲の広い順に
                    {{ cveRows(s.scanId, sev.key).length }} 件を表示しています。
                  </p>
                  <table>
                    <thead>
                      <tr>
                        <th>脆弱性 ID</th>
                        <th>パッケージ</th>
                        <th>検出バージョン</th>
                        <th>修正バージョン</th>
                        <th>対象イメージ</th>
                        <th>外部到達</th>
                        <th>概要</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr
                        v-for="r in cveRows(s.scanId, sev.key)"
                        :key="sev.key + r.id"
                      >
                        <td class="mono small">{{ r.id }}</td>
                        <td class="mono small">{{ joinList(r.pkgs) }}</td>
                        <td class="mono small">{{ joinList(r.installed) }}</td>
                        <td class="mono small">
                          <template v-if="r.fixed.length > 0">
                            {{ joinList(r.fixed) }}
                          </template>
                          <span v-else class="muted">未提供</span>
                        </td>
                        <td class="small">
                          <span :title="r.images.join('\n')">
                            {{ r.imageCount }} 件
                          </span>
                          <div class="mono muted" style="margin-top: 2px">
                            {{ shortImages(r.images) }}
                          </div>
                        </td>
                        <td class="small">
                          <span
                            v-if="exposedOf(r).length > 0"
                            class="tag ng"
                            :title="exposedOf(r).join('\n')"
                          >
                            到達あり {{ exposedOf(r).length }} 件
                          </span>
                          <span v-else class="muted">クラスター内のみ</span>
                        </td>
                        <td class="small">{{ r.title || "-" }}</td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </div>
            </template>
          </div>
        </details>
      </section>
    </template>

    <template v-else-if="tab === 'cluster'">
      <section class="section">
        <h2>対象クラスターの選択</h2>
        <p class="section-note" style="margin-top: 0">
          スポーク側のクラスターの中で動いている Pod のイメージを
          1 回きりで検査します。 ハブから kernel 越しに対象クラスターの
          Pod を列挙し、 Trivy はハブで走ります。 kubeconfig が登録されて
          いるクラスターだけが対象に出ます。 ハブ ({{ HUB_CLUSTER }}) 自身はここには
          出さず、 「コンテナーイメージ (ハブ)」 タブで扱います。
        </p>

        <div v-if="clustersError" class="note ng small">
          クラスター一覧を取れませんでした: {{ clustersError }}
        </div>

        <div class="card">
          <div class="row" style="gap: 12px; align-items: center; flex-wrap: wrap">
            <div class="field" style="min-width: 240px">
              <label>クラスター</label>
              <select
                v-model="selectedCluster"
                :disabled="targetableClusters.length === 0"
                @change="loadClusterScans"
              >
                <option value="" disabled>選んでください</option>
                <option
                  v-for="c in targetableClusters"
                  :key="c.name"
                  :value="c.name"
                >
                  {{ c.name }} ({{ c.env || c.distribution || "環境不明" }})
                </option>
              </select>
            </div>
            <span class="spacer" />
            <button
              :disabled="runClusterBusy || !selectedCluster"
              @click="runClusterNow"
            >
              {{ runClusterBusy ? "作成中…" : "今すぐ実行" }}
            </button>
          </div>
          <p
            v-if="runClusterMessage"
            class="note small"
            :class="runClusterOk ? 'ok' : 'ng'"
            style="margin-top: 8px"
          >{{ runClusterMessage }}</p>
          <p v-if="targetableClusters.length === 0" class="muted small" style="margin-top: 8px">
            検査できるクラスターがありません。
            kubeconfig が kernel に登録されているクラスターが対象です。
          </p>
        </div>

        <div v-if="selectedCluster" class="card" style="margin-top: 12px">
          <table>
            <tbody>
              <tr>
                <th style="width: 120px">予定</th>
                <td class="small">
                  定期実行はありません。 「今すぐ実行」 を押したときだけ動きます。
                </td>
              </tr>
              <tr>
                <th>いま</th>
                <td>
                  <template v-if="clusterRunningJob">
                    <span class="tag run">実行中</span>
                    <span class="muted small" style="margin-left: 8px">
                      開始 {{ fmtJst(parseUtc(clusterRunningJob.startTime || "")) }}
                      (経過 {{ fmtElapsed(clusterRunningJob.elapsedSeconds) }})
                    </span>
                  </template>
                  <span v-else class="tag idle">未実行</span>
                </td>
              </tr>
              <tr>
                <th>前回</th>
                <td v-if="clusterLastJob">
                  {{ fmtJst(parseUtc(clusterLastJob.startTime || "")) }}
                  <span
                    class="tag"
                    :class="clusterLastJob.status === '成功' ? 'ok' : 'ng'"
                    style="margin-left: 8px"
                  >{{ clusterLastJob.status }}</span>
                  <span
                    v-if="clusterLastJob.elapsedSeconds != null"
                    class="muted small"
                    style="margin-left: 8px"
                  >所要 {{ fmtElapsed(clusterLastJob.elapsedSeconds) }}</span>
                </td>
                <td v-else class="muted small">記録なし</td>
              </tr>
            </tbody>
          </table>
          <p v-if="otherClusterRunningJob" class="muted small" style="margin: 8px 0 0">
            ほかの検査が実行中です
            ({{ otherClusterRunningJob.targetCluster || otherClusterRunningJob.name }})。
            同時には 1 本しか走らせないので、 終わってから押してください。
          </p>
        </div>

        <details
          v-if="nonTargetableClusters.length > 0"
          class="fold"
          style="margin-top: 8px"
        >
          <summary>
            <span class="muted small">
              検査できないクラスター ({{ nonTargetableClusters.length }} 件)
            </span>
          </summary>
          <div class="body">
            <table>
              <thead>
                <tr>
                  <th>クラスター</th>
                  <th>環境</th>
                  <th>状態</th>
                  <th>理由</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="c in nonTargetableClusters" :key="c.name">
                  <td class="mono small">{{ c.name }}</td>
                  <td class="small">{{ c.env || c.distribution || "-" }}</td>
                  <td class="small">{{ c.status }}</td>
                  <td class="small">{{ c.note || "-" }}</td>
                </tr>
              </tbody>
            </table>
          </div>
        </details>
      </section>

      <section v-if="selectedCluster" class="section">
        <h2>{{ selectedCluster }} の検査結果</h2>
        <p class="section-note" style="margin-top: 0">
          index の cluster 項目が <strong>{{ selectedCluster }}</strong>
          のものだけを集めています。 直近 30 件まで出します。
        </p>

        <h3 style="margin: 8px 0">まず直すもの</h3>
        <p class="section-note" style="margin-top: 0">
          <strong>{{ selectedCluster }}</strong> の外部から到達できる経路に
          あるイメージに限った、 固有の CVE の数です。 手を打つ順番は
          ここから決めます。 クラスターの中だけで動くイメージの指摘は、
          下の「クラスター全体」に入ります。
        </p>
        <div v-if="!clusterExposureUsable" class="note ng small">
          到達経路を調べられませんでした: {{ clusterExposureError }}
          外部到達の件数は出せません。 下の「クラスター全体」で判断して
          ください。
        </div>
        <div v-else class="metrics">
          <div class="metric" v-for="s in TOP_SEVERITIES" :key="'clex' + s.key">
            <div class="label">{{ s.label }}</div>
            <div class="value">
              <template v-if="clusterLatestScan && clusterExpStats[clusterLatestScan.scanId]">
                {{ clusterLatestExpCve(s.key) }}
              </template>
              <span v-else class="muted">…</span>
            </div>
            <div class="muted small">外部到達の固有 CVE</div>
          </div>
          <div class="metric">
            <div class="label">外部到達イメージ</div>
            <div class="value">{{ clusterExposedImages.length }}</div>
            <div class="muted small">
              このクラスター内で外に出ている Pod のイメージ数
            </div>
          </div>
        </div>

        <div
          v-if="clusterExposureUsable"
          class="note info small"
          style="margin-top: 8px"
        >
          判定の根拠:
          <template v-if="clusterExposureMeta.tunnelOk">
            cloudflared トンネルに載っているホスト名
            {{ clusterExposureMeta.tunnelHosts.length }} 件を確認。
          </template>
          <template v-else-if="clusterExposureMeta.tunnelNote">
            {{ clusterExposureMeta.tunnelNote }}
          </template>
          <template v-else>
            このクラスターに cloudflared のトンネル設定は見つかりませんでした
            (別の経路で公開しているクラスターの可能性があります)。
          </template>
          ノードは
          <template v-if="clusterExposureMeta.nodePublic">
            公開アドレスあり ({{ clusterExposureMeta.nodePublicAddrs.join(", ") }})。
          </template>
          <template v-else>私有アドレスのみ。</template>
          Pod は {{ clusterExposureMeta.checkedPods }} 件を調べました。
        </div>

        <h3 style="margin: 16px 0 8px">クラスター全体</h3>
        <div class="metrics">
          <div class="metric">
            <div class="label">検査回数</div>
            <div class="value">{{ clusterScans.length }}</div>
          </div>
          <div class="metric" v-for="s in SEVERITIES" :key="'cl' + s.key">
            <div class="label">{{ s.label }}</div>
            <div class="value">
              <template v-if="clusterLatestScan">
                {{ clusterLatestCve(s.key) }}
              </template>
              <span v-else class="muted">…</span>
            </div>
            <div class="muted small">固有の CVE</div>
          </div>
        </div>

        <div v-if="clusterLatestScan" class="muted small" style="margin-top: 8px">
          上の件数は、 全体を調べた最新の検査
          ({{ fmtJst(parseUtc(clusterLatestScan.startedAt)) }}) の値です。
        </div>
        <div v-else-if="clusterScans.length === 0 && !clusterLoading" class="note info small" style="margin-top: 8px">
          このクラスターの検査の記録はまだありません。
          「今すぐ実行」 を押すと、 Trivy がハブから起動します。
        </div>

        <div v-if="clusterError" class="note ng small" style="margin-top: 8px">
          {{ clusterError }}
        </div>

        <div class="card" style="margin-top: 12px">
          <div class="row">
            <div class="field" style="min-width: 200px">
              <label>深刻度で絞る</label>
              <select v-model="sevFilter">
                <option value="">すべて</option>
                <option v-for="s in SEVERITIES" :key="'clf' + s.key" :value="s.key">
                  {{ s.label }} だけ
                </option>
                <option value="critical+high">緊急と重要だけ</option>
              </select>
            </div>
            <span class="spacer" />
            <span class="muted small">明細の表示に効きます。</span>
          </div>
        </div>

        <details
          v-for="(s, idx) in clusterScans"
          :key="'cls' + s.scanId"
          class="fold"
          :open="idx === 0"
          @toggle="onOpenClusterScan(s.scanId, $event)"
        >
          <summary>
            <span class="tag" :class="clusterHeadClass(s)">
              {{ clusterHeadLabel(s) }}
            </span>
            <span
              v-if="isTargeted(s)"
              class="tag run"
              :title="'対象: ' + s.patterns.join(', ')"
            >
              対象を絞った検査
            </span>
            <span
              v-if="s.status === 'partial' || s.status === 'failed'"
              class="tag idle"
            >
              {{ s.status === "partial" ? "一部のイメージで失敗" : "失敗" }}
            </span>
            <strong>{{ s.target || s.scanId }}</strong>
            <span class="spacer" />
            <span class="muted small">{{ fmtJst(parseUtc(s.startedAt)) }}</span>
          </summary>

          <div class="body">
            <table>
              <tbody>
                <tr>
                  <th style="width: 150px">検査 ID</th>
                  <td class="mono small">{{ s.scanId }}</td>
                </tr>
                <tr>
                  <th>開始</th>
                  <td>{{ fmtJst(parseUtc(s.startedAt)) }}</td>
                </tr>
                <tr v-if="s.status">
                  <th>状態</th>
                  <td>{{ s.status }}</td>
                </tr>
              </tbody>
            </table>

            <h3 style="margin: 16px 0 8px">
              外部から到達できる経路の指摘 ({{ exposedSeverityLabel() }})
            </h3>
            <p class="section-note" style="margin-top: 0">
              {{ selectedCluster }} の外部から到達できる経路 (トンネル /
              Ingress / NodePort / LoadBalancer) が受けている Pod の
              イメージに限って、 {{ exposedSeverityLabel() }}の指摘を出します。
              クラスターの中だけで動くイメージの指摘は、 この下の
              「指摘の内訳」 に入ります。
            </p>
            <div v-if="clusterExposureError" class="note ng small">
              到達経路を調べられませんでした: {{ clusterExposureError }}
              この一覧は空になります。
            </div>
            <div v-else-if="!clusterGroups[s.scanId]" class="muted small">
              読み込み中…
            </div>
            <div
              v-else-if="clusterExposedCve(s.scanId).length === 0"
              class="note ok small"
            >
              外部から到達できる経路に、 緊急と重要の指摘はありません。
            </div>
            <div v-else class="card" style="overflow-x: auto">
              <p class="section-note" style="margin-top: 0">
                固有の CVE {{ clusterExposedCve(s.scanId).length }} 件。
                外部に出ているイメージを含むものだけを並べています。
              </p>
              <table>
                <thead>
                  <tr>
                    <th>深刻度</th>
                    <th>脆弱性 ID</th>
                    <th>パッケージ</th>
                    <th>検出バージョン</th>
                    <th>修正バージョン</th>
                    <th>外部に出ているイメージ</th>
                    <th>対応</th>
                    <th>概要</th>
                  </tr>
                </thead>
                <tbody>
                  <tr
                    v-for="r in clusterExposedCve(s.scanId)"
                    :key="'clex' + r.id"
                  >
                    <td>
                      <span class="tag" :class="sevClass(r.severity)">
                        {{ sevLabel(r.severity) }}
                      </span>
                    </td>
                    <td class="mono small">{{ r.id }}</td>
                    <td class="mono small">{{ joinList(r.pkgs) }}</td>
                    <td class="mono small">{{ joinList(r.installed) }}</td>
                    <td class="mono small">
                      <template v-if="r.fixed.length > 0">
                        {{ joinList(r.fixed) }}
                      </template>
                      <span v-else class="muted">未提供</span>
                    </td>
                    <td class="small">
                      <div
                        v-for="img in clusterExposedOf(r)"
                        :key="img"
                        class="mono"
                        :title="clusterExposureWhy(img).join(' / ')"
                      >
                        {{ img }}
                        <span class="muted">
                          — {{ clusterExposureWhy(img).join(" / ") }}
                        </span>
                      </div>
                    </td>
                    <td class="small">
                      <template v-for="img in clusterExposedOf(r)" :key="'fix' + img + r.id">
                        <div style="margin-bottom: 4px">
                          <template v-if="remediationFor(img, r.id)">
                            <span
                              class="tag"
                              :class="remediationStateClass(remediationFor(img, r.id))"
                              :title="remediationFor(img, r.id)?.fix_commit_sha || ''"
                            >{{ remediationStateLabel(remediationFor(img, r.id)) }}</span>
                            <button
                              v-if="remediationFor(img, r.id) && remediationFor(img, r.id)!.state === 'fixing' && !remediationFor(img, r.id)!.rolled_back_at"
                              class="quiet"
                              style="margin-left: 4px; font-size: 11px"
                              :disabled="fixBusy[fixKey(img, r.id)]"
                              @click="rollbackFix(remediationFor(img, r.id)!.remediation_id, img, r.id)"
                            >
                              {{ fixBusy[fixKey(img, r.id)] ? "…" : "ロールバック" }}
                            </button>
                          </template>
                          <template v-else-if="moduleFor(img)">
                            <button
                              style="font-size: 11px"
                              :disabled="fixBusy[fixKey(img, r.id)]"
                              @click="applyFix(img, r.id)"
                            >
                              {{ fixBusy[fixKey(img, r.id)] ? "発火中…" : "脆弱性を修正" }}
                            </button>
                            <span class="muted small" style="display: block">
                              {{ modulesFor(img).join("、 ") }}
                            </span>
                          </template>
                          <template v-else>
                            <span class="muted small">管轄外</span>
                          </template>
                          <p
                            v-if="fixMessage[fixKey(img, r.id)]"
                            class="note small"
                            :class="fixOk[fixKey(img, r.id)] ? 'ok' : 'ng'"
                            style="margin: 4px 0 0; font-size: 11px"
                          >{{ fixMessage[fixKey(img, r.id)] }}</p>
                        </div>
                      </template>
                    </td>
                    <td class="small">{{ r.title || "-" }}</td>
                  </tr>
                </tbody>
              </table>
            </div>

            <h3 style="margin: 16px 0 8px">指摘の内訳</h3>
            <div v-if="!clusterGroups[s.scanId]" class="muted small">読み込み中…</div>
            <div v-else-if="clusterShownSeverities(s.scanId).length === 0" class="muted small">
              <template v-if="sevFilter">
                絞り込みに当てはまる指摘はありません。
              </template>
              <template v-else>指摘はありません。</template>
            </div>
            <template v-else>
              <p class="section-note">
                対処は、 そのイメージに入っているパッケージを
                「検出バージョン」 から 「修正バージョン」 へ上げることです。
                1 行が 1 つの CVE です。
              </p>
              <div v-for="sev in clusterShownSeverities(s.scanId)" :key="'clsev' + sev.key">
                <div class="row" style="margin-top: 12px">
                  <span class="tag" :class="sevClass(sev.key)">
                    {{ sev.label }}
                  </span>
                  <strong>{{ clusterStat(s.scanId, sev.key).cve }} 件</strong>
                  <span class="spacer" />
                  <span class="muted small">
                    検出 {{ clusterStat(s.scanId, sev.key).rows }} 箇所
                  </span>
                </div>
                <div class="card" style="overflow-x: auto">
                  <table>
                    <thead>
                      <tr>
                        <th>脆弱性 ID</th>
                        <th>パッケージ</th>
                        <th>検出バージョン</th>
                        <th>修正バージョン</th>
                        <th>対象イメージ</th>
                        <th>外部到達</th>
                        <th>対応</th>
                        <th>概要</th>
                      </tr>
                    </thead>
                    <tbody>
                      <tr
                        v-for="r in clusterCveRows(s.scanId, sev.key)"
                        :key="'clrow' + sev.key + r.id"
                      >
                        <td class="mono small">{{ r.id }}</td>
                        <td class="mono small">{{ joinList(r.pkgs) }}</td>
                        <td class="mono small">{{ joinList(r.installed) }}</td>
                        <td class="mono small">
                          <template v-if="r.fixed.length > 0">
                            {{ joinList(r.fixed) }}
                          </template>
                          <span v-else class="muted">未提供</span>
                        </td>
                        <td class="small">
                          <span :title="r.images.join('\n')">
                            {{ r.imageCount }} 件
                          </span>
                          <div class="mono muted" style="margin-top: 2px">
                            {{ shortImages(r.images) }}
                          </div>
                        </td>
                        <td class="small">
                          <span
                            v-if="clusterExposedOf(r).length > 0"
                            class="tag ng"
                            :title="clusterExposedOf(r).join('\n')"
                          >
                            到達あり {{ clusterExposedOf(r).length }} 件
                          </span>
                          <span v-else-if="!clusterExposureUsable" class="muted">
                            到達経路は不明
                          </span>
                          <span v-else class="muted">クラスター内のみ</span>
                        </td>
                        <td class="small">
                          <template v-for="img in managedImagesForFix(r)" :key="'clfix' + img + r.id">
                            <div style="margin-bottom: 4px">
                              <template v-if="remediationFor(img, r.id)">
                                <span
                                  class="tag"
                                  :class="remediationStateClass(remediationFor(img, r.id))"
                                  :title="remediationFor(img, r.id)?.fix_commit_sha || ''"
                                >{{ remediationStateLabel(remediationFor(img, r.id)) }}</span>
                                <button
                                  v-if="remediationFor(img, r.id) && remediationFor(img, r.id)!.state === 'fixing' && !remediationFor(img, r.id)!.rolled_back_at"
                                  class="quiet"
                                  style="margin-left: 4px; font-size: 11px"
                                  :disabled="fixBusy[fixKey(img, r.id)]"
                                  @click="rollbackFix(remediationFor(img, r.id)!.remediation_id, img, r.id)"
                                >
                                  {{ fixBusy[fixKey(img, r.id)] ? "…" : "ロールバック" }}
                                </button>
                              </template>
                              <template v-else-if="moduleFor(img)">
                                <button
                                  style="font-size: 11px"
                                  :disabled="fixBusy[fixKey(img, r.id)]"
                                  @click="applyFix(img, r.id)"
                                >
                                  {{ fixBusy[fixKey(img, r.id)] ? "発火中…" : "脆弱性を修正" }}
                                </button>
                                <span class="muted small" style="display: block">
                                  {{ modulesFor(img).join("、 ") }}
                                </span>
                              </template>
                              <p
                                v-if="fixMessage[fixKey(img, r.id)]"
                                class="note small"
                                :class="fixOk[fixKey(img, r.id)] ? 'ok' : 'ng'"
                                style="margin: 4px 0 0; font-size: 11px"
                              >{{ fixMessage[fixKey(img, r.id)] }}</p>
                            </div>
                          </template>
                          <span v-if="managedImagesForFix(r).length === 0" class="muted small">
                            管轄外
                          </span>
                        </td>
                        <td class="small">{{ r.title || "-" }}</td>
                      </tr>
                    </tbody>
                  </table>
                </div>
              </div>
            </template>
          </div>
        </details>
      </section>
    </template>

  </div>
</template>

<script setup lang="ts">
import { osSearch, osAggregate } from "~/utils/opensearch";
import { fmtJst, parseUtc } from "~/utils/format";

//  深刻度の表記は IPA や JVN が使っている 4 段階に揃える。
//  「致命」は日本語として通じないので使わない。
//  括弧の中は CVSS v3 の基本値の範囲 (Trivy が付ける深刻度の根拠)。
const SEVERITIES = [
  { key: "critical", label: "緊急", cvss: "9.0 以上", note: "すぐに直すもの" },
  { key: "high", label: "重要", cvss: "7.0 〜 8.9", note: "早めに直すもの" },
  { key: "medium", label: "警告", cvss: "4.0 〜 6.9", note: "計画して直すもの" },
  { key: "low", label: "注意", cvss: "3.9 以下", note: "様子を見るもの" },
  //  Trivy が CVSS を付けられなかったもの。件数が多いので隠さず出す。
  { key: "unknown", label: "不明", cvss: "評価なし", note: "評価が未定のもの" },
];

//  「まず直すもの」に出す深刻度。外部到達の緊急と重要だけ。
const TOP_SEVERITIES = SEVERITIES.slice(0, 2);

//  CVE の明細は composite 集計で 1 回 CVE_PAGE 件ずつ、 全件取り切る。
//  以前は terms の size=100 で深刻度ごとに打ち切っていて、 件数の少ない
//  CVE (1 イメージだけの指摘など) が表に出なかった (2026-11-21、
//  example-cluster-101 の CVE-2026-106451 が見えなかった)。
const CVE_PAGE = 500;
//  取り切りの安全弁。 1 深刻度あたり CVE_PAGE × CVE_MAX_PAGES 件まで。
const CVE_MAX_PAGES = 60;

//  この画面でいう「ハブ」。 検査が常時走っているのはこのクラスター。
//  他のスポーククラスターは「クラスター別検査」タブから個別に発火する。
const HUB_CLUSTER = String(useRuntimeConfig().public.hubCluster);

//  明細に当てる深刻度の絞り込み。空ならすべて。
const sevFilter = ref("");

//  外部から到達できるイメージと、その理由。/api/exposure が返す。
//  深刻度 (CVSS) には到達性が入っていないので、こちらで持って区別する。
const exposure = ref<Record<string, string[]>>({});
const exposureError = ref("");

function exposureWhy(image: string): string[] {
  return exposure.value[String(image || "")] || [];
}

function isExposed(image: string): boolean {
  return exposureWhy(image).length > 0;
}

const exposedImages = computed(() => Object.keys(exposure.value));

//  到達経路の取得は 1 回だけ走らせ、終わるまで待てるようにしておく。
//  これが無いと、検査を開いたときに到達経路がまだ空のまま明細を取りに行き、
//  該当なしとして「緊急と重要の指摘はありません」と出てしまう。
let exposureLoad: Promise<void> | null = null;
function ensureExposure(): Promise<void> {
  if (!exposureLoad) exposureLoad = loadExposure();
  return exposureLoad;
}

async function loadExposure(): Promise<void> {
  try {
    const r = await $fetch<any>("/api/exposure", { query: { cluster: HUB_CLUSTER } });
    if (r?.ok) {
      exposure.value = r.reasons || {};
      exposureError.value = "";
    } else {
      exposure.value = {};
      exposureError.value = String(r?.error || "到達経路を調べられません");
    }
  } catch (err: unknown) {
    exposure.value = {};
    exposureError.value = err instanceof Error ? err.message : String(err);
  }
}

//  検査のスケジュール (CronJob vuln-scanner) と直近の Job の状況。
//  /api/vuln_scanner が返す。画面の冒頭に「予定 / いま / 前回 / 次回」を
//  並べるためここで持つ。
interface ScannerJob {
  name: string;
  startTime: string | null;
  completionTime: string | null;
  status: string;
  elapsedSeconds: number | null;
  succeeded: number;
  failed: number;
  active: number;
}
interface MobileCron {
  name: string;
  schedule: string;
  timeZone: string;
  scheduleHuman: string;
  suspend: boolean;
  lastScheduleTime: string | null;
  lastSuccessfulTime: string | null;
  nextScheduleTime: string | null;
}
interface ClusterScanJob extends ScannerJob {
  targetCluster: string;
}
interface ScannerState {
  ok: boolean;
  error: string;
  running: boolean;
  clusterRunning: boolean;
  clusterJobs: ClusterScanJob[];
  mobile: MobileCron[];
  cronjob: {
    schedule: string;
    scheduleHuman: string;
    suspend: boolean;
    lastScheduleTime: string | null;
    lastSuccessfulTime: string | null;
    nextScheduleTime: string | null;
  };
  jobs: ScannerJob[];
}
const scanner = ref<ScannerState>({
  ok: false,
  error: "",
  running: false,
  clusterRunning: false,
  clusterJobs: [],
  mobile: [],
  cronjob: {
    schedule: "",
    scheduleHuman: "",
    suspend: false,
    lastScheduleTime: null,
    lastSuccessfulTime: null,
    nextScheduleTime: null,
  },
  jobs: [],
});

const scannerRunningJobs = computed(() =>
  scanner.value.jobs.filter((j) => j.status === "実行中"),
);

//  一覧は startTime 降順なので、「終わっている最新の Job」を頭から探す。
const scannerLastJob = computed(
  () => scanner.value.jobs.find((j) => j.status !== "実行中") || null,
);

//  クラスター別検査タブ用。 選んでいるクラスターの Job だけを見る。
const clusterRunningJob = computed(
  () =>
    scanner.value.clusterJobs.find(
      (j) => j.targetCluster === selectedCluster.value && j.status === "実行中",
    ) || null,
);
const clusterLastJob = computed(
  () =>
    scanner.value.clusterJobs.find(
      (j) => j.targetCluster === selectedCluster.value && j.status !== "実行中",
    ) || null,
);
//  選んでいないクラスターの検査、 またはハブの検査が実行中なら、
//  「今すぐ実行」 が断られるので知らせる。
const otherClusterRunningJob = computed(() => {
  const other = scanner.value.clusterJobs.find(
    (j) => j.targetCluster !== selectedCluster.value && j.status === "実行中",
  );
  if (other) return other;
  const hub = scanner.value.jobs.find((j) => j.status === "実行中");
  return hub ? { ...hub, targetCluster: `ハブ (${HUB_CLUSTER})` } : null;
});

function mobileCronLabel(name: string): string {
  if (name === "mobile-scan") return "ソースの検査";
  if (name === "mobile-binary-scan") return "バイナリの検査";
  return name;
}

async function loadScanner(): Promise<void> {
  try {
    const r = await $fetch<any>("/api/vuln_scanner", { query: { cluster: HUB_CLUSTER } });
    if (r?.ok) {
      scanner.value = {
        ok: true,
        error: "",
        running: Boolean(r.running),
        clusterRunning: Boolean(r.clusterRunning),
        clusterJobs: Array.isArray(r.clusterJobs) ? r.clusterJobs : [],
        mobile: Array.isArray(r.mobile) ? r.mobile : [],
        cronjob: {
          schedule: String(r.cronjob?.schedule || ""),
          scheduleHuman: String(r.cronjob?.scheduleHuman || ""),
          suspend: Boolean(r.cronjob?.suspend),
          lastScheduleTime: r.cronjob?.lastScheduleTime || null,
          lastSuccessfulTime: r.cronjob?.lastSuccessfulTime || null,
          nextScheduleTime: r.cronjob?.nextScheduleTime || null,
        },
        jobs: Array.isArray(r.jobs) ? r.jobs : [],
      };
    } else {
      scanner.value = {
        ...scanner.value,
        ok: false,
        error: String(r?.error || "状況を取れません"),
      };
    }
  } catch (err: unknown) {
    scanner.value = {
      ...scanner.value,
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

//  経過秒を「1 時間 5 分」のように整形する。
function fmtElapsed(sec: number | null): string {
  if (sec == null || !Number.isFinite(sec)) return "";
  const s = Math.max(0, Math.round(sec));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = s % 60;
  if (h > 0) return `${h} 時間 ${m} 分`;
  if (m > 0) return `${m} 分 ${ss} 秒`;
  return `${ss} 秒`;
}

//  ログイン中の利用者。アクションの表示は管理者のみ。
//  他画面と同じパターン: !rolesKnown (= 取得失敗) なら表示側に倒す。
const me = await useMe();
const canWrite = computed(() => !me.value.rolesKnown || me.value.isAdmin);

//  「今すぐ実行」。/api/vuln_scanner_run を叩き、security ネームスペースに
//  ad hoc Job を作る。CronJob の次の定期実行には影響しない。
const runBusy = ref(false);
const runMessage = ref("");
const runOk = ref(true);

async function runNow(): Promise<void> {
  if (runBusy.value) return;
  runBusy.value = true;
  runMessage.value = "";
  try {
    const r = await $fetch<any>("/api/vuln_scanner_run", { method: "POST" });
    if (r?.ok) {
      runOk.value = true;
      runMessage.value = String(r.message || "検査を開始しました。");
      //  いま走り始めたので、状況を 1 回取り直して「いま」表示を更新。
      await loadScanner();
    } else {
      runOk.value = false;
      runMessage.value = String(r?.error || "開始できませんでした。");
    }
  } catch (err: unknown) {
    runOk.value = false;
    runMessage.value = err instanceof Error ? err.message : String(err);
  } finally {
    runBusy.value = false;
  }
}

//  「予定を変える」。毎日 / 毎週 / カスタム の 3 択で cron 式を組み立て、
//  /api/vuln_scanner_schedule に送って vuln-scanner.yaml を書き換える。
const showScheduleForm = ref(false);
const schedulePreset = ref<"daily" | "weekly" | "custom">("daily");
const scheduleDow = ref("0");
//  CronJob vuln-scanner は timeZone: Asia/Tokyo なので、 入力も cron 式も日本時間。
const scheduleTime = ref("05:00");
const scheduleCron = ref("");
const scheduleBusy = ref(false);
const scheduleMessage = ref("");
const scheduleOk = ref(true);

//  組み立て中の cron 式。空ならボタン disabled にして送らない。
const scheduleCronPreview = computed(() => {
  if (schedulePreset.value === "custom") {
    return scheduleCron.value.trim();
  }
  const m = scheduleTime.value.trim().match(/^(\d{1,2}):(\d{2})$/);
  if (!m) return "";
  const hh = parseInt(m[1], 10);
  const mm = parseInt(m[2], 10);
  if (hh < 0 || hh > 23 || mm < 0 || mm > 59) return "";
  if (schedulePreset.value === "daily") {
    return `${mm} ${hh} * * *`;
  }
  const dow = parseInt(scheduleDow.value, 10);
  if (!Number.isFinite(dow) || dow < 0 || dow > 6) return "";
  return `${mm} ${hh} * * ${dow}`;
});

async function applySchedule(): Promise<void> {
  const next = scheduleCronPreview.value;
  if (!next) {
    scheduleOk.value = false;
    scheduleMessage.value = "cron 式を組み立てられません。入力を確認してください。";
    return;
  }
  if (scheduleBusy.value) return;
  scheduleBusy.value = true;
  scheduleMessage.value = "";
  try {
    const r = await $fetch<any>("/api/vuln_scanner_schedule", {
      method: "POST",
      body: { schedule: next },
    });
    if (r?.ok) {
      scheduleOk.value = true;
      const sha = String(r.commitSha || "").slice(0, 7);
      scheduleMessage.value =
        String(r.message || "GitHub に反映しました。") +
        (sha ? ` (commit ${sha})` : "");
      //  schedule が CronJob に効くのは Fleet polling の後 (数分)。
      //  ここで loadScanner しても古い schedule が返るので、呼ばない。
    } else {
      scheduleOk.value = false;
      scheduleMessage.value = String(r?.error || "反映できませんでした。");
    }
  } catch (err: unknown) {
    scheduleOk.value = false;
    scheduleMessage.value = err instanceof Error ? err.message : String(err);
  } finally {
    scheduleBusy.value = false;
  }
}

/*  深刻度の表記は索引によって大文字小文字が混ざるので、小文字に揃えて比べる。
    モバイルの指摘 (1 行 = 1 指摘) で使う。 */
function filterBySev<T extends { severity: string }>(list: T[]): T[] {
  if (!sevFilter.value) return list;
  const want =
    sevFilter.value === "critical+high" ? ["critical", "high"] : [sevFilter.value];
  return list.filter((f) => want.includes(String(f.severity || "").toLowerCase()));
}

function sevShown(key: string): boolean {
  if (!sevFilter.value) return true;
  if (sevFilter.value === "critical+high") return key === "critical" || key === "high";
  return key === sevFilter.value;
}

//  「外部から到達できる経路の指摘」の表に並べる深刻度を返す。
//  絞り込みなし / 「緊急と重要だけ」 の既定は 緊急 + 重要。 個別の
//  絞り込みなら その 1 つだけにする。 利用者が 「緊急だけ」 と選んだのに
//  この表に重要の CVE まで並ぶのは期待に反するため。
function exposedSeverities(): string[] {
  if (!sevFilter.value || sevFilter.value === "critical+high") {
    return ["critical", "high"];
  }
  return [sevFilter.value];
}

//  その深刻度の並びを見出しに書き出す。 「緊急・重要」 や 「警告」 のように。
function exposedSeverityLabel(): string {
  return exposedSeverities()
    .map((k) => {
      const s = SEVERITIES.find((x) => x.key === k);
      return s ? s.label : k;
    })
    .join("・");
}

interface Scan {
  scanId: string;
  target: string;
  module: string;
  status: string;
  startedAt: string;
  critical: number;
  high: number;
  medium: number;
  low: number;
  //  Trivy が失敗したイメージが JSON の配列で入っている。
  //  status が partial のときの中身がこれ。
  errorMessage: string;
  //  "all" なら全部、"targeted" なら patterns のイメージだけ。
  //  絞り込んだ検査を全体の数字として読むと、クラスター全体が
  //  きれいになったように見えてしまうので区別する。
  scope: string;
  patterns: string[];
}

//  1 行 = 1 つの CVE。同じ CVE が複数のイメージやパッケージに入っていても
//  まとめて 1 件として扱う。検査の記録はイメージとパッケージごとに
//  行が分かれているので、集計 (aggregation) でまとめてから受け取る。
interface CveRow {
  id: string;
  severity: string;
  pkgs: string[];
  installed: string[];
  //  上流で修正が出ていないときは空。
  fixed: string[];
  images: string[];
  imageCount: number;
  //  検出箇所の数 (Pod とコンテナーの重複を含む生の行数)。
  rows: number;
  title: string;
}

interface SevStat {
  key: string;
  //  固有の CVE の数。画面に出すのはこれ。
  cve: number;
  //  検出箇所の数。参考値。
  rows: number;
  //  修正バージョンが出ていない CVE の数。
  nofix: number;
}

interface MobileEvent {
  eventId: string;
  app: string;
  platform: string;
  at: string;
  high: number;
}

const tab = ref<"image" | "cluster" | "mobile">("image");
const scans = ref<Scan[]>([]);
//  検査ごと、深刻度ごとの CVE 一覧。
const groups = ref<Record<string, Record<string, CveRow[]>>>({});
//  検査ごと、深刻度ごとの件数。一覧より先に出せるよう別に取る。
const cveStats = ref<Record<string, Record<string, SevStat>>>({});
//  同じ形で、外部から到達できるイメージに限った件数。
//  見出しと指標はこちらを主役にする。
const expStats = ref<Record<string, Record<string, SevStat>>>({});
//  その検査で実際に調べたイメージ。到達ありなのに入っていないものを
//  「結果が無い」として出すために使う。
const scanImages = ref<Record<string, string[]>>({});
const mobile = ref<MobileEvent[]>([]);
const mobileFindings = ref<Record<string, any[]>>({});
const error = ref("");
const loading = ref(false);
const lastAt = ref<Date | null>(null);

function str(v: unknown): string {
  return v === undefined || v === null ? "" : String(v);
}
function num(v: unknown): number {
  const n = Number(v);
  return Number.isFinite(n) ? n : 0;
}

function joinList(xs: string[]): string {
  if (!xs || xs.length === 0) return "-";
  return xs.join(", ");
}

function shortImages(xs: string[]): string {
  if (!xs || xs.length === 0) return "";
  const head = xs.slice(0, 2).map((x) => x.replace(/^index\.docker\.io\//, ""));
  return xs.length > 2 ? `${head.join(", ")} ほか` : head.join(", ");
}

function exposedOf(r: CveRow): string[] {
  return (r.images || []).filter(isExposed);
}

function stat(scanId: string, key: string): SevStat {
  return (
    cveStats.value[scanId]?.[key] || { key, cve: 0, rows: 0, nofix: 0 }
  );
}

function expStat(scanId: string, key: string): SevStat {
  return expStats.value[scanId]?.[key] || { key, cve: 0, rows: 0, nofix: 0 };
}

//  到達経路を調べられなかったときは、外部到達の数を信用してはいけない。
//  0 件と出すと「外に出ているものは無い」と読まれてしまう。
const exposureUsable = computed(() => !exposureError.value);

function cveRows(scanId: string, key: string): CveRow[] {
  return groups.value[scanId]?.[key] || [];
}

function shownSeverities(scanId: string) {
  return SEVERITIES.filter(
    (s) => sevShown(s.key) && cveRows(scanId, s.key).length > 0,
  );
}

function exposedCve(scanId: string): CveRow[] {
  const out: CveRow[] = [];
  for (const key of exposedSeverities()) {
    for (const r of cveRows(scanId, key)) {
      if (exposedOf(r).length > 0) out.push(r);
    }
  }
  return out;
}

//  検査記録の error_message は Trivy が失敗したイメージの JSON の配列。
//  [{"image": "...", "digest": "...", "error": "..."}, ...]
function failedImages(s: Scan): string[] {
  const raw = (s.errorMessage || "").trim();
  if (!raw) return [];
  try {
    const arr = JSON.parse(raw);
    if (!Array.isArray(arr)) return [];
    return arr.map((x: any) => String(x?.image || "")).filter((x) => x !== "");
  } catch {
    return [];
  }
}

//  外部に出ているのに Trivy が失敗したイメージ。何も分かっていない。
function exposedFailed(s: Scan): string[] {
  const bad = new Set(failedImages(s));
  return exposedImages.value.filter((img) => bad.has(img)).sort();
}

//  外部に出ているのに、この検査の索引に 1 行も無いイメージ。
//  検査の対象外だったか、指摘が 0 件だったかは索引からは区別できない
//  (指摘が 0 件なら行が作られないため)。失敗したものは上で別に出す。
function exposedNoRecord(s: Scan): string[] {
  const seen = new Set(scanImages.value[s.scanId] || []);
  if (seen.size === 0) return [];
  const bad = new Set(failedImages(s));
  return exposedImages.value
    .filter((img) => !seen.has(img) && !bad.has(img))
    .sort();
}

//  見出しは外部から到達できる CVE の数で出す。
//  検査全体の数を見出しにすると、直さなくてよいものを含んだ大きな数が
//  主役になる。2026-11-03 の絞り込み検査では、全体の緊急が 9 件でも
//  外から到達できる緊急は 1 件だけだった。手を打つ数はこちらである。
//  全体の数は右側に添える。
function headLabel(s: Scan): string {
  const st = cveStats.value[s.scanId];
  if (!st) {
    if (s.critical > 0) return "緊急あり";
    if (s.high > 0) return "重要あり";
    return "指摘なし";
  }

  const c = st.critical?.cve || 0;
  const h = st.high?.cve || 0;

  //  到達経路が分からないときは全体の数で出し、そうと明記する。
  if (!exposureUsable.value) {
    if (c > 0) return `緊急 ${c} 件 (到達経路は不明)`;
    if (h > 0) return `重要 ${h} 件 (到達経路は不明)`;
    return "指摘なし";
  }

  const ec = expStat(s.scanId, "critical").cve;
  const eh = expStat(s.scanId, "high").cve;
  if (ec > 0) return `外部到達の緊急 ${ec} 件`;
  if (eh > 0) return `外部到達の重要 ${eh} 件`;
  if (c > 0 || h > 0) return "外部到達なし";
  return "指摘なし";
}

function headClass(s: Scan): string {
  const st = cveStats.value[s.scanId];
  if (!st) {
    if (s.critical > 0) return "ng";
    if (s.high > 0) return "run";
    return "ok";
  }
  if (!exposureUsable.value) {
    if ((st.critical?.cve || 0) > 0) return "ng";
    if ((st.high?.cve || 0) > 0) return "run";
    return "ok";
  }
  if (expStat(s.scanId, "critical").cve > 0) return "ng";
  if (expStat(s.scanId, "high").cve > 0) return "run";
  return "ok";
}

function headCounts(s: Scan): string {
  const st = cveStats.value[s.scanId];
  if (!st) return "件数を数えています";
  const c = st.critical?.cve || 0;
  const h = st.high?.cve || 0;
  const m = st.medium?.cve || 0;
  return `全体の CVE 緊急 ${c} / 重要 ${h} / 警告 ${m}`;
}

async function load(): Promise<void> {
  loading.value = true;
  lastAt.value = new Date();

  //  この画面の最初のタブは「ハブ (rag) の中で動いている Pod のイメージ」
  //  を扱う。 クラスター別検査タブで他クラスターの検査結果が入ってきても、
  //  ここでは cluster=rag に絞って読む。
  const [scanGot, mobileGot] = await Promise.all([
    osSearch<any>(
      "vuln_scans",
      {
        size: 50,
        query: { term: { cluster: HUB_CLUSTER } },
        sort: [{ started_at: { order: "desc", unmapped_type: "date" } }],
      },
      40,
    ),
    osSearch<any>(
      "vuln_events",
      {
        size: 50,
        query: { term: { target_type: "mobile_app" } },
        sort: [{ created_at: { order: "desc", unmapped_type: "date" } }],
      },
      40,
    ),
  ]);

  loading.value = false;

  if (!scanGot.ok && !mobileGot.ok) {
    error.value = `検査結果を取得できません: ${scanGot.error || mobileGot.error}`;
    return;
  }
  error.value = "";

  if (scanGot.ok) {
    scans.value = scanGot.hits.map((s: any) => {
      //  索引の項目名は severity_count (単数)。summary や severity_counts を
      //  読もうとしていたため、件数がすべて 0 になり、緊急が 612 件あっても
      //  「問題なし」と表示されていた。
      //  なお、この値は検出箇所の数 (行数) で、固有の CVE 数ではない。
      const sum = s.severity_count || s.severity_counts || s.summary || {};
      return {
        scanId: str(s.scan_id || s._id),
        target: str(s.target || s.image_ref || s.image),
        module: str(s.module),
        status: str(s.status),
        startedAt: str(s.started_at || s.created_at),
        critical: num(sum.CRITICAL ?? sum.critical),
        high: num(sum.HIGH ?? sum.high),
        medium: num(sum.MEDIUM ?? sum.medium),
        low: num(sum.LOW ?? sum.low),
        errorMessage: str(s.error_message),
        scope: str(s.scan_scope),
        patterns: Array.isArray(s.target_image_patterns)
          ? s.target_image_patterns.map((p: unknown) => str(p))
          : [],
      };
    });
    //  件数は索引側で数える。待たずに先へ進む。
    loadCveCounts();
  }

  if (mobileGot.ok) {
    mobile.value = mobileGot.hits.map((e: any) => {
      const sum = e.severity_count || e.severity_counts || e.summary || {};
      return {
        eventId: str(e.event_id || e._id),
        app: str(e.app || e.app_name || e.target),
        platform: str(e.platform),
        at: str(e.created_at || e.started_at),
        high: num(sum.HIGH ?? sum.high) + num(sum.CRITICAL ?? sum.critical),
      };
    });
  }
}

//  全部の検査について、深刻度ごとの固有 CVE 数を 1 回の集計で取る。
//  検査ごとに問い合わせると件数ぶんの往復になるため、scan_id で束ねる。
//
//  同じ集計で「外部から到達できるイメージに限った数」も取る。これが
//  実際に手を打つ数である。全体の数を先に見せると、直さなくてよいものを
//  含んだ大きな数が主役になってしまう。
async function loadCveCounts(): Promise<void> {
  //  外部到達の数を数えるので、先に到達経路を揃える。
  await ensureExposure();
  const imgs = exposedImages.value;

  const sevAgg = {
    terms: { field: "severity", size: 10 },
    aggs: { cve: { cardinality: { field: "vulnerability_id" } } },
  };

  const got = await osAggregate(
    "vuln_findings",
    {
      scan: {
        terms: { field: "scan_id", size: 60 },
        aggs: {
          sev: sevAgg,
          exposed: {
            filter: {
              terms: { image: imgs.length > 0 ? imgs : ["__no_exposed_image__"] },
            },
            aggs: { sev: sevAgg },
          },
        },
      },
    },
    //  ハブの scan_id だけを集計対象にする。 他のクラスター検査の findings も
    //  同じ索引に入るため、 絞らないと scan 60 件の枠が他クラスターで埋まり、
    //  ハブの最近の検査が漏れることがある。
    { term: { cluster: HUB_CLUSTER } },
    60,
  );
  if (!got.ok) return;

  const readSev = (buckets: any[]): Record<string, SevStat> => {
    const per: Record<string, SevStat> = {};
    for (const sb of buckets || []) {
      const key = String(sb.key || "").toLowerCase();
      per[key] = { key, cve: num(sb.cve?.value), rows: num(sb.doc_count), nofix: 0 };
    }
    return per;
  };

  const all: Record<string, Record<string, SevStat>> = {};
  const exp: Record<string, Record<string, SevStat>> = {};
  for (const b of got.aggs?.scan?.buckets || []) {
    const id = String(b.key);
    all[id] = readSev(b.sev?.buckets);
    exp[id] = readSev(b.exposed?.sev?.buckets);
  }
  //  既に検査を開いて nofix まで入っているものは消さない。
  cveStats.value = { ...all, ...cveStats.value };
  expStats.value = exp;
}

function isTargeted(s: Scan): boolean {
  return s.scope === "targeted" || s.patterns.length > 0;
}

//  上部の指標は「全体を調べた検査」だけを使う。
//  イメージを 1 つ直したあとに流す絞り込み検査が履歴の先頭に来ると、
//  その数字をクラスター全体の数字として読んでしまう。
const latestFull = computed(() => scans.value.find((s) => !isTargeted(s)));

const latestCve = computed(() => {
  const s = latestFull.value;
  const st = s ? cveStats.value[s.scanId] : undefined;
  if (!st) return {} as Record<string, number>;
  const out: Record<string, number> = {};
  for (const sev of SEVERITIES) out[sev.key] = st[sev.key]?.cve || 0;
  return out;
});

const latestSeverity = computed(() => {
  const s = latestFull.value;
  if (!s) return {} as Record<string, number>;
  return { critical: s.critical, high: s.high, medium: s.medium, low: s.low };
});

//  CVE 1 件ぶんの中身。 ハブとクラスター別の両方で使う。
const CVE_SUB_AGGS = {
  pkg: { terms: { field: "package_name", size: 8 } },
  inst: { terms: { field: "installed_version", size: 4 } },
  fix: { terms: { field: "fixed_version", size: 4 } },
  img: { terms: { field: "image", size: 25 } },
  imgn: { cardinality: { field: "image" } },
  top: { top_hits: { size: 1, _source: ["title"] } },
};

function toCveRow(cb: any, id: string, severity: string): CveRow {
  return {
    id,
    severity,
    pkgs: (cb.pkg?.buckets || []).map((x: any) => String(x.key)),
    installed: (cb.inst?.buckets || []).map((x: any) => String(x.key)),
    fixed: (cb.fix?.buckets || [])
      .map((x: any) => String(x.key))
      .filter((v: string) => v !== ""),
    images: (cb.img?.buckets || []).map((x: any) => String(x.key)),
    imageCount: num(cb.imgn?.value),
    rows: num(cb.doc_count),
    title: String(cb.top?.hits?.hits?.[0]?._source?.title || ""),
  };
}

//  1 つの検査・1 つの深刻度の CVE を、 composite 集計の after_key で
//  ページを送りながら全件取る。 severity は索引に入っている値そのまま
//  (例: "CRITICAL")。
async function fetchAllCveRows(
  scanId: string,
  severity: string,
): Promise<{ ok: boolean; rows: CveRow[]; truncated: boolean; error: string }> {
  const rows: CveRow[] = [];
  let after: Record<string, unknown> | undefined;
  for (let page = 0; page < CVE_MAX_PAGES; page++) {
    const composite: Record<string, unknown> = {
      size: CVE_PAGE,
      sources: [{ id: { terms: { field: "vulnerability_id" } } }],
    };
    if (after) composite.after = after;
    const got = await osAggregate(
      "vuln_findings",
      { cve: { composite, aggs: CVE_SUB_AGGS } },
      {
        bool: {
          filter: [{ term: { scan_id: scanId } }, { term: { severity } }],
        },
      },
      60,
    );
    if (!got.ok) return { ok: false, rows, truncated: false, error: got.error };
    const buckets: any[] = got.aggs?.cve?.buckets || [];
    for (const cb of buckets) {
      rows.push(toCveRow(cb, String(cb.key?.id ?? ""), severity));
    }
    after = got.aggs?.cve?.after_key;
    if (!after || buckets.length < CVE_PAGE) {
      return { ok: true, rows, truncated: false, error: "" };
    }
  }
  return { ok: true, rows, truncated: true, error: "" };
}

async function onOpenScan(scanId: string, ev: Event): Promise<void> {
  const el = ev.target as HTMLDetailsElement;
  if (!el.open || groups.value[scanId]) return;

  //  到達経路が揃うまで待つ。待たずに進むと、イメージの一覧が空のまま
  //  到達ありを判定して、該当なしと表示されてしまう。
  await ensureExposure();

  //  1 行 1 件の明細をそのまま取ると、同じ CVE が Pod とコンテナーの数だけ
  //  並び、取得の打ち切りにも埋もれる。索引側で CVE ごとにまとめる。
  const got = await osAggregate(
    "vuln_findings",
    {
      images: { terms: { field: "image", size: 400 } },
      sev: {
        terms: { field: "severity", size: 10 },
        aggs: {
          cve_total: { cardinality: { field: "vulnerability_id" } },
          nofix: {
            filter: {
              bool: {
                should: [
                  { bool: { must_not: { exists: { field: "fixed_version" } } } },
                  { term: { fixed_version: "" } },
                ],
                minimum_should_match: 1,
              },
            },
            aggs: { cve: { cardinality: { field: "vulnerability_id" } } },
          },
        },
      },
    },
    { term: { scan_id: scanId } },
    60,
  );

  if (!got.ok) {
    groups.value = { ...groups.value, [scanId]: {} };
    scanImages.value = { ...scanImages.value, [scanId]: [] };
    error.value = `明細を取得できません: ${got.error}`;
    return;
  }

  const perSev: Record<string, CveRow[]> = {};
  const stats: Record<string, SevStat> = {};

  const sevBuckets: any[] = got.aggs?.sev?.buckets || [];
  const fetched = await Promise.all(
    sevBuckets.map((sb) => fetchAllCveRows(scanId, String(sb.key))),
  );

  for (let i = 0; i < sevBuckets.length; i++) {
    const sb = sevBuckets[i];
    const f = fetched[i];
    const key = String(sb.key || "").toLowerCase();
    if (!f.ok) error.value = `明細の一部を取得できません: ${f.error}`;
    const rows: CveRow[] = f.rows;
    stats[key] = {
      key,
      //  cardinality は 3,000 件を超えると概数になるので、 取り切れたときは
      //  実際に取れた行数を件数とする。
      cve: f.ok && !f.truncated ? rows.length : num(sb.cve_total?.value),
      rows: num(sb.doc_count),
      nofix: num(sb.nofix?.cve?.value),
    };

    //  外部に出ているものを先に、次に影響するイメージの多い順。
    rows.sort((a, b) => {
      const ae = exposedOf(a).length > 0 ? 0 : 1;
      const be = exposedOf(b).length > 0 ? 0 : 1;
      if (ae !== be) return ae - be;
      return b.imageCount - a.imageCount;
    });

    perSev[key] = rows;
  }

  groups.value = { ...groups.value, [scanId]: perSev };
  scanImages.value = {
    ...scanImages.value,
    [scanId]: (got.aggs?.images?.buckets || []).map((b: any) => String(b.key)),
  };
  cveStats.value = {
    ...cveStats.value,
    [scanId]: { ...(cveStats.value[scanId] || {}), ...stats },
  };
}

async function onOpenMobile(eventId: string, ev: Event): Promise<void> {
  const el = ev.target as HTMLDetailsElement;
  if (!el.open || mobileFindings.value[eventId]) return;

  const got = await osSearch<any>(
    "vuln_findings_mobile",
    { size: 300, query: { term: { event_id: eventId } } },
    40,
  );

  mobileFindings.value = {
    ...mobileFindings.value,
    [eventId]: got.ok
      ? got.hits.map((f: any) => ({
          severity: str(f.severity),
          title: str(f.title || f.rule || f.check),
          description: str(f.description || f.detail),
          file: str(f.file || f.path),
        }))
      : [],
  };
}

function sevLabel(s: string): string {
  return (
    {
      CRITICAL: "緊急", HIGH: "重要", MEDIUM: "警告", LOW: "注意", UNKNOWN: "不明",
      critical: "緊急", high: "重要", medium: "警告", low: "注意", unknown: "不明",
    }[s] || s || "-"
  );
}

function sevClass(s: string): string {
  const up = (s || "").toUpperCase();
  if (up === "CRITICAL" || up === "HIGH") return "ng";
  if (up === "MEDIUM") return "run";
  return "idle";
}

//  ───────── クラスター別検査タブ ─────────
//  他スポーククラスターの中の Pod を 1 回きりで検査する口。 ハブの週次
//  CronJob とは別経路で、 /api/vuln_scanner_run_cluster が security
//  ネームスペースに Job を起こす。 検査の結果は vuln_findings /
//  vuln_scans の index に cluster=<選択したクラスター> で入るので、
//  結果の見方はハブタブと同じだが、 外部到達性の照合はしていない
//  (別クラスターの Ingress 情報を今はまだ持っていないため)。

interface ClusterInfo {
  name: string;
  env: string;
  distribution: string;
  status: string;
  rancher: boolean;
  isHub: boolean;
  canTarget: boolean;
  note: string;
}

const clusters = ref<ClusterInfo[]>([]);
const clustersError = ref("");
const targetableClusters = computed(() =>
  clusters.value.filter((c) => c.canTarget),
);
const nonTargetableClusters = computed(() =>
  //  ハブはこのタブの対象ではないので、 「検査できない」 側にも出さない。
  clusters.value.filter((c) => !c.canTarget && !c.isHub),
);
const selectedCluster = ref<string>("");

const clusterScans = ref<Scan[]>([]);
const clusterGroups = ref<Record<string, Record<string, CveRow[]>>>({});
const clusterCveStats = ref<Record<string, Record<string, SevStat>>>({});
//  外部から到達できるイメージに限った件数。 「まず直すもの」 の見出しは
//  こちらを主役にする。 ハブタブの expStats と同じ形。
const clusterExpStats = ref<Record<string, Record<string, SevStat>>>({});
const clusterLoading = ref(false);
const clusterError = ref("");

//  選択中のクラスターの外部到達情報。 /api/exposure?cluster=<X> で取る。
//  ハブタブの exposure と同じ形 (image → 到達経路の理由リスト)。
const clusterExposure = ref<Record<string, string[]>>({});
const clusterExposureError = ref("");
const clusterExposureMeta = ref<{
  tunnelOk: boolean;
  tunnelHosts: string[];
  tunnelNote: string;
  nodePublic: boolean;
  nodePublicAddrs: string[];
  notRoutedIngress: string[];
  checkedPods: number;
}>({
  tunnelOk: false,
  tunnelHosts: [],
  tunnelNote: "",
  nodePublic: false,
  nodePublicAddrs: [],
  notRoutedIngress: [],
  checkedPods: 0,
});

const clusterExposedImages = computed(() => Object.keys(clusterExposure.value));
const clusterExposureUsable = computed(() => !clusterExposureError.value);

function clusterExposureWhy(image: string): string[] {
  return clusterExposure.value[String(image || "")] || [];
}

function clusterIsExposed(image: string): boolean {
  return clusterExposureWhy(image).length > 0;
}

function clusterExposedOf(r: CveRow): string[] {
  return (r.images || []).filter(clusterIsExposed);
}

const runClusterBusy = ref(false);
const runClusterMessage = ref("");
const runClusterOk = ref(true);

//  ───────── 対応 (remediation) ─────────
//  /api/vuln_cluster_modules が返す image → モジュール対応と、
//  /api/vuln_remediations が返す対応記録を持つ。 ボタンを押すと
//  /api/vuln_apply_fix または /api/vuln_rollback_fix を叩く。
interface ModuleInfo {
  name: string;
  bundle: string;
  repo: string;
  branch: string;
  paths: string[];
  images: string[];
  isInhouse: boolean;
  fixAction: string;
}
interface Remediation {
  remediation_id: string;
  cluster: string;
  module: string;
  image_repo: string;
  vulnerability_id: string;
  state: string;
  fix_action: string;
  before_image?: string | null;
  after_image?: string | null;
  fix_commit_sha?: string | null;
  fix_commit_url?: string | null;
  rolled_back_at?: string | null;
  rollback_commit_sha?: string | null;
  resolved_at?: string | null;
  initiated_at: string;
  initiated_by?: string | null;
  notes?: string | null;
}

const clusterModules = ref<ModuleInfo[]>([]);
const imageToModule = ref<Record<string, string>>({});
const clusterRemediations = ref<Remediation[]>([]);
const fixBusy = ref<Record<string, boolean>>({});
const fixMessage = ref<Record<string, string>>({});
const fixOk = ref<Record<string, boolean>>({});

function splitImgTag(image: string): { ref: string; tag: string } {
  if (image.includes("@")) {
    return { ref: image.split("@", 1)[0], tag: "" };
  }
  const slash = image.lastIndexOf("/");
  const after = slash >= 0 ? image.slice(slash + 1) : image;
  const colon = after.indexOf(":");
  if (colon < 0) return { ref: image, tag: "" };
  return {
    ref: image.slice(0, slash + 1) + after.slice(0, colon),
    tag: after.slice(colon + 1),
  };
}

function remediationFor(image: string, cve: string): Remediation | undefined {
  const { ref } = splitImgTag(image);
  return clusterRemediations.value.find(
    (r) => r.image_repo === ref && r.vulnerability_id === cve,
  );
}

//  このクラスターで、 この image (タグまで同じ) を使っているモジュールを
//  全部返す。 grafana のように 1 つのイメージが複数のモジュールに入っている
//  ことがある。 同じ GitRepo に Bundle が複数あると同じ名前が並ぶので、
//  名前でまとめる。
//  以前はタグを外した名前の前方一致でも拾っていたが、 python:3.9-slim が
//  example-common の python:3.12-slim に引っかかるなど誤るのでやめた。
function modulesFor(image: string): string[] {
  const out: string[] = [];
  for (const m of clusterModules.value) {
    if ((m.images || []).includes(image) && !out.includes(m.name)) {
      out.push(m.name);
    }
  }
  return out;
}

function moduleFor(image: string): string {
  return modulesFor(image)[0] || "";
}

//  自社のレジストリーにあるイメージは上流の版を入れ替えても直らない。
//  修正の経路はモジュール単位ではなく、 イメージごとに決める。
//  install.sh が入れたときは Gitea のレジストリー (NUXT_PUBLIC_IMAGE_REGISTRY)。
const INHOUSE_REGISTRIES = [String(useRuntimeConfig().public.imageRegistry || "")].filter(Boolean);

function fixActionFor(image: string): string {
  return INHOUSE_REGISTRIES.some((p) => image.startsWith(p))
    ? "inhouse_rebuild"
    : "upstream_tag_swap";
}

//  指摘の内訳 table の 対応 列に出すイメージを選ぶ。
//  管轄モジュールがある、 または対応記録が既にある ものだけ。
//  それ以外 (管轄外) は列を空にし、 下の muted 「管轄外」 を出す。
function managedImagesForFix(r: { id: string; images: string[] }): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const img of r.images) {
    if (seen.has(img)) continue;
    if (moduleFor(img) || remediationFor(img, r.id)) {
      out.push(img);
      seen.add(img);
    }
  }
  return out;
}

function remediationStateLabel(r: Remediation | undefined): string {
  if (!r) return "";
  if (r.state === "fixed") return "対応済み";
  if (r.rolled_back_at) return "ロールバック済み";
  if (r.state === "fixing") return "対応中";
  return r.state;
}

function remediationStateClass(r: Remediation | undefined): string {
  if (!r) return "";
  if (r.state === "fixed") return "ok";
  if (r.rolled_back_at) return "idle";
  if (r.state === "fixing") return "run";
  return "";
}

function fixKey(image: string, cve: string): string {
  const { ref } = splitImgTag(image);
  return `${ref}|${cve}`;
}

async function loadClusterModules(): Promise<void> {
  if (!selectedCluster.value) {
    clusterModules.value = [];
    imageToModule.value = {};
    return;
  }
  try {
    const r = await $fetch<any>("/api/vuln_cluster_modules", {
      query: { cluster: selectedCluster.value },
    });
    if (r?.ok) {
      clusterModules.value = (r.modules || []) as ModuleInfo[];
      imageToModule.value = r.imageToModule || {};
    } else {
      clusterModules.value = [];
      imageToModule.value = {};
    }
  } catch {
    clusterModules.value = [];
    imageToModule.value = {};
  }
}

async function loadClusterRemediations(): Promise<void> {
  if (!selectedCluster.value) {
    clusterRemediations.value = [];
    return;
  }
  try {
    const r = await $fetch<any>("/api/vuln_remediations", {
      query: { cluster: selectedCluster.value, limit: 500 },
    });
    if (r?.ok) {
      clusterRemediations.value = (r.items || []) as Remediation[];
    } else {
      clusterRemediations.value = [];
    }
  } catch {
    clusterRemediations.value = [];
  }
}

async function applyFix(image: string, cve: string): Promise<void> {
  const key = fixKey(image, cve);
  const mod = moduleFor(image);
  if (!mod) {
    fixOk.value = { ...fixOk.value, [key]: false };
    fixMessage.value = {
      ...fixMessage.value,
      [key]: "このイメージは OpenSpoke の管轄外 (Fleet GitRepo に属していない) ため、 ここからは修正できません。",
    };
    return;
  }
  if (fixBusy.value[key]) return;
  fixBusy.value = { ...fixBusy.value, [key]: true };
  fixMessage.value = { ...fixMessage.value, [key]: "" };
  try {
    const fixAction = fixActionFor(image);
    const r = await $fetch<any>("/api/vuln_apply_fix", {
      method: "POST",
      body: {
        cluster: selectedCluster.value,
        module: mod,
        image,
        vulnerabilityId: cve,
        fixAction,
      },
    });
    if (r?.ok) {
      fixOk.value = { ...fixOk.value, [key]: true };
      fixMessage.value = {
        ...fixMessage.value,
        [key]: String(r.message || "修正を発火しました。"),
      };
      await loadClusterRemediations();
    } else {
      fixOk.value = { ...fixOk.value, [key]: false };
      fixMessage.value = {
        ...fixMessage.value,
        [key]: String(r?.error || "失敗しました。"),
      };
    }
  } catch (err: unknown) {
    fixOk.value = { ...fixOk.value, [key]: false };
    fixMessage.value = {
      ...fixMessage.value,
      [key]: err instanceof Error ? err.message : String(err),
    };
  } finally {
    fixBusy.value = { ...fixBusy.value, [key]: false };
  }
}

async function rollbackFix(
  remediationId: string,
  image: string,
  cve: string,
): Promise<void> {
  const key = fixKey(image, cve);
  if (fixBusy.value[key]) return;
  fixBusy.value = { ...fixBusy.value, [key]: true };
  fixMessage.value = { ...fixMessage.value, [key]: "" };
  try {
    const r = await $fetch<any>("/api/vuln_rollback_fix", {
      method: "POST",
      body: { remediationId },
    });
    if (r?.ok) {
      fixOk.value = { ...fixOk.value, [key]: true };
      fixMessage.value = {
        ...fixMessage.value,
        [key]: String(r.message || "ロールバックしました。"),
      };
      await loadClusterRemediations();
    } else {
      fixOk.value = { ...fixOk.value, [key]: false };
      fixMessage.value = {
        ...fixMessage.value,
        [key]: String(r?.error || "失敗しました。"),
      };
    }
  } catch (err: unknown) {
    fixOk.value = { ...fixOk.value, [key]: false };
    fixMessage.value = {
      ...fixMessage.value,
      [key]: err instanceof Error ? err.message : String(err),
    };
  } finally {
    fixBusy.value = { ...fixBusy.value, [key]: false };
  }
}

async function loadClusters(): Promise<void> {
  try {
    const r = await $fetch<any>("/api/vuln_scan_clusters");
    if (r?.ok) {
      clusters.value = (r.clusters || []) as ClusterInfo[];
      clustersError.value = String(r.kubeconfigWarning || "");
      //  選択済みが対象から消えたら、 canTarget な最初のものに差し替える。
      const stillOk = clusters.value.some(
        (c) => c.name === selectedCluster.value && c.canTarget,
      );
      if (!stillOk) {
        const first = targetableClusters.value[0];
        selectedCluster.value = first ? first.name : "";
      }
      if (selectedCluster.value) {
        await loadClusterScans();
      }
    } else {
      clusters.value = [];
      clustersError.value = String(r?.error || "クラスター一覧を取れません。");
    }
  } catch (err: unknown) {
    clusters.value = [];
    clustersError.value = err instanceof Error ? err.message : String(err);
  }
}

async function loadClusterExposure(): Promise<void> {
  if (!selectedCluster.value) {
    clusterExposure.value = {};
    clusterExposureError.value = "";
    return;
  }
  try {
    const r = await $fetch<any>("/api/exposure", {
      query: { cluster: selectedCluster.value },
    });
    if (r?.ok) {
      clusterExposure.value = r.reasons || {};
      clusterExposureError.value = "";
      clusterExposureMeta.value = {
        tunnelOk: Boolean(r.tunnelOk),
        tunnelHosts: Array.isArray(r.tunnelHosts) ? r.tunnelHosts : [],
        tunnelNote: String(r.tunnelNote || ""),
        nodePublic: Boolean(r.nodePublic),
        nodePublicAddrs: Array.isArray(r.nodePublicAddrs) ? r.nodePublicAddrs : [],
        notRoutedIngress: Array.isArray(r.notRoutedIngress) ? r.notRoutedIngress : [],
        checkedPods: num(r.checkedPods),
      };
    } else {
      clusterExposure.value = {};
      clusterExposureError.value = String(r?.error || "到達経路を調べられません");
    }
  } catch (err: unknown) {
    clusterExposure.value = {};
    clusterExposureError.value = err instanceof Error ? err.message : String(err);
  }
}

async function loadClusterScans(): Promise<void> {
  if (!selectedCluster.value) {
    clusterScans.value = [];
    return;
  }
  clusterLoading.value = true;
  try {
    const got = await osSearch<any>(
      "vuln_scans",
      {
        size: 30,
        query: { term: { cluster: selectedCluster.value } },
        sort: [{ started_at: { order: "desc", unmapped_type: "date" } }],
      },
      40,
    );
    if (!got.ok) {
      clusterError.value = `検査履歴を取得できません: ${got.error}`;
      clusterScans.value = [];
      clusterGroups.value = {};
      clusterCveStats.value = {};
      clusterExpStats.value = {};
      return;
    }
    clusterError.value = "";
    clusterScans.value = got.hits.map((s: any) => {
      const sum = s.severity_count || s.severity_counts || s.summary || {};
      return {
        scanId: str(s.scan_id || s._id),
        target: str(s.target || s.image_ref || s.image),
        module: str(s.module),
        status: str(s.status),
        startedAt: str(s.started_at || s.created_at),
        critical: num(sum.CRITICAL ?? sum.critical),
        high: num(sum.HIGH ?? sum.high),
        medium: num(sum.MEDIUM ?? sum.medium),
        low: num(sum.LOW ?? sum.low),
        errorMessage: str(s.error_message),
        scope: str(s.scan_scope),
        patterns: Array.isArray(s.target_image_patterns)
          ? s.target_image_patterns.map((p: unknown) => str(p))
          : [],
      };
    });
    //  クラスターが切り替わったら、 前の明細は捨てる。
    clusterGroups.value = {};
    //  到達経路を先に揃える。 CVE 集計の 「外部到達」 の絞り込みに使うため。
    await loadClusterExposure();
    await loadClusterCveCounts();
    //  モジュール対応と対応記録も並行で取る。 これは CVE 行の 「脆弱性を
    //  修正」 ボタン / badge 表示に使う。
    await Promise.all([loadClusterModules(), loadClusterRemediations()]);

    //  最新の全体検査の明細を先回りで取る。 画面は :open="idx === 0" で
    //  最初の検査を開いて見せるが、 Vue では初期マウント時の open 属性で
    //  @toggle イベントは自動で発火しないことがあるので、 利用者が
    //  手動で開くのを待たず、 ここで取りに行く。 これをしないと、
    //  指標に 「外部到達の緊急 N 件」 と出ているのに、 下の
    //  「外部から到達できる経路の指摘」 の表が空のままになる。
    const latest = clusterScans.value.find((s) => !isTargeted(s));
    if (latest) {
      //  await はしない。 残りの指標表示を妨げないよう裏で走らせる。
      ensureClusterScanDetails(latest.scanId);
    }
  } finally {
    clusterLoading.value = false;
  }
}

async function loadClusterCveCounts(): Promise<void> {
  if (!selectedCluster.value) return;
  const sevAgg = {
    terms: { field: "severity", size: 10 },
    aggs: { cve: { cardinality: { field: "vulnerability_id" } } },
  };
  const imgs = clusterExposedImages.value;
  const got = await osAggregate(
    "vuln_findings",
    {
      scan: {
        terms: { field: "scan_id", size: 60 },
        aggs: {
          sev: sevAgg,
          exposed: {
            filter: {
              terms: { image: imgs.length > 0 ? imgs : ["__no_exposed_image__"] },
            },
            aggs: { sev: sevAgg },
          },
        },
      },
    },
    { term: { cluster: selectedCluster.value } },
    60,
  );
  if (!got.ok) return;

  const readSev = (buckets: any[]): Record<string, SevStat> => {
    const per: Record<string, SevStat> = {};
    for (const sb of buckets || []) {
      const key = String(sb.key || "").toLowerCase();
      per[key] = { key, cve: num(sb.cve?.value), rows: num(sb.doc_count), nofix: 0 };
    }
    return per;
  };

  const all: Record<string, Record<string, SevStat>> = {};
  const exp: Record<string, Record<string, SevStat>> = {};
  for (const b of got.aggs?.scan?.buckets || []) {
    const id = String(b.key);
    all[id] = readSev(b.sev?.buckets);
    exp[id] = readSev(b.exposed?.sev?.buckets);
  }
  //  既に onOpenClusterScan で nofix まで入っている scanId は消さない。
  clusterCveStats.value = { ...all, ...clusterCveStats.value };
  clusterExpStats.value = exp;
}

//  指定 scan の CVE 明細をもし未取得なら引いてくる。 検査の折りたたみを
//  開いた時 (onOpenClusterScan) と、 検査一覧を取り直した直後に最新の
//  検査を先回りで埋める時の両方から呼ぶ。 「外部到達の緊急 X 件」 と
//  指標が出るのに、 明細の表が空のまま折り畳みを開かないと中身が
//  見えないのは不親切なので、 最新の検査だけは待たずに埋める。
async function ensureClusterScanDetails(scanId: string): Promise<void> {
  if (!scanId || clusterGroups.value[scanId]) return;

  const got = await osAggregate(
    "vuln_findings",
    {
      sev: {
        terms: { field: "severity", size: 10 },
        aggs: {
          cve_total: { cardinality: { field: "vulnerability_id" } },
        },
      },
    },
    { term: { scan_id: scanId } },
    60,
  );
  if (!got.ok) {
    clusterGroups.value = { ...clusterGroups.value, [scanId]: {} };
    return;
  }
  const perSev: Record<string, CveRow[]> = {};
  const stats: Record<string, SevStat> = {};
  const sevBuckets: any[] = got.aggs?.sev?.buckets || [];
  const fetched = await Promise.all(
    sevBuckets.map((sb) => fetchAllCveRows(scanId, String(sb.key))),
  );
  for (let i = 0; i < sevBuckets.length; i++) {
    const sb = sevBuckets[i];
    const f = fetched[i];
    const key = String(sb.key || "").toLowerCase();
    if (!f.ok) clusterError.value = `明細の一部を取得できません: ${f.error}`;
    const rows: CveRow[] = f.rows;
    stats[key] = {
      key,
      cve: f.ok && !f.truncated ? rows.length : num(sb.cve_total?.value),
      rows: num(sb.doc_count),
      nofix: 0,
    };
    //  表示順は影響するイメージの多い順 (このタブは外部到達性を見ないので
    //  並べ替えの第一候補は imageCount)。
    rows.sort((a, b) => b.imageCount - a.imageCount);
    perSev[key] = rows;
  }
  clusterGroups.value = { ...clusterGroups.value, [scanId]: perSev };
  clusterCveStats.value = {
    ...clusterCveStats.value,
    [scanId]: { ...(clusterCveStats.value[scanId] || {}), ...stats },
  };
}

//  折り畳みの開閉イベントの受け口。 中身の取得本体は
//  ensureClusterScanDetails が持つ。
async function onOpenClusterScan(scanId: string, ev: Event): Promise<void> {
  const el = ev.target as HTMLDetailsElement;
  if (!el.open) return;
  await ensureClusterScanDetails(scanId);
}

async function runClusterNow(): Promise<void> {
  if (runClusterBusy.value) return;
  if (!selectedCluster.value) {
    runClusterOk.value = false;
    runClusterMessage.value = "クラスターを選んでください。";
    return;
  }
  runClusterBusy.value = true;
  runClusterMessage.value = "";
  try {
    const r = await $fetch<any>("/api/vuln_scanner_run_cluster", {
      method: "POST",
      body: { targetCluster: selectedCluster.value },
    });
    if (r?.ok) {
      runClusterOk.value = true;
      runClusterMessage.value = String(r.message || "検査を開始しました。");
    } else {
      runClusterOk.value = false;
      runClusterMessage.value = String(r?.error || "開始できませんでした。");
    }
  } catch (err: unknown) {
    runClusterOk.value = false;
    runClusterMessage.value = err instanceof Error ? err.message : String(err);
  } finally {
    runClusterBusy.value = false;
  }
}

function clusterStat(scanId: string, key: string): SevStat {
  return (
    clusterCveStats.value[scanId]?.[key] || { key, cve: 0, rows: 0, nofix: 0 }
  );
}

function clusterExpStat(scanId: string, key: string): SevStat {
  return (
    clusterExpStats.value[scanId]?.[key] || { key, cve: 0, rows: 0, nofix: 0 }
  );
}

function clusterCveRows(scanId: string, key: string): CveRow[] {
  return clusterGroups.value[scanId]?.[key] || [];
}

function clusterShownSeverities(scanId: string) {
  return SEVERITIES.filter(
    (s) => sevShown(s.key) && clusterCveRows(scanId, s.key).length > 0,
  );
}

const clusterLatestScan = computed(() =>
  clusterScans.value.find((s) => !isTargeted(s)),
);

function clusterLatestCve(key: string): number {
  const latest = clusterLatestScan.value;
  if (!latest) return 0;
  return clusterStat(latest.scanId, key).cve;
}

function clusterLatestExpCve(key: string): number {
  const latest = clusterLatestScan.value;
  if (!latest) return 0;
  return clusterExpStat(latest.scanId, key).cve;
}

//  検査を開いた時の明細から、 外部到達するイメージを含む CVE だけを並べる。
//  ハブタブの exposedCve と同じ考え方。 利用者が 「緊急だけ」 と絞り込んだ
//  ときは 緊急 だけに、 既定の 「緊急と重要だけ」 では両方にする。
function clusterExposedCve(scanId: string): CveRow[] {
  const out: CveRow[] = [];
  for (const key of exposedSeverities()) {
    for (const r of clusterCveRows(scanId, key)) {
      if (clusterExposedOf(r).length > 0) out.push(r);
    }
  }
  return out;
}

function clusterHeadLabel(s: Scan): string {
  const st = clusterCveStats.value[s.scanId];
  if (!st) {
    if (s.critical > 0) return "緊急あり";
    if (s.high > 0) return "重要あり";
    return "指摘なし";
  }

  const c = st.critical?.cve || 0;
  const h = st.high?.cve || 0;

  //  到達経路が分からないときは全体の数で、 分かるときは外部到達の数で。
  //  ハブタブと同じ考え方。
  if (!clusterExposureUsable.value) {
    if (c > 0) return `緊急 ${c} 件 (到達経路は不明)`;
    if (h > 0) return `重要 ${h} 件 (到達経路は不明)`;
    return "指摘なし";
  }
  const ec = clusterExpStat(s.scanId, "critical").cve;
  const eh = clusterExpStat(s.scanId, "high").cve;
  if (ec > 0) return `外部到達の緊急 ${ec} 件`;
  if (eh > 0) return `外部到達の重要 ${eh} 件`;
  if (c > 0 || h > 0) return "外部到達なし";
  return "指摘なし";
}

function clusterHeadClass(s: Scan): string {
  const st = clusterCveStats.value[s.scanId];
  if (!st) {
    if (s.critical > 0) return "ng";
    if (s.high > 0) return "run";
    return "ok";
  }
  if (!clusterExposureUsable.value) {
    if ((st.critical?.cve || 0) > 0) return "ng";
    if ((st.high?.cve || 0) > 0) return "run";
    return "ok";
  }
  if (clusterExpStat(s.scanId, "critical").cve > 0) return "ng";
  if (clusterExpStat(s.scanId, "high").cve > 0) return "run";
  return "ok";
}

//  上部の「再読み込み」が叩く入口。 どのタブを開いていても、
//  そのタブで見ているものがすべて取り直されるようにしておく。
async function reloadAll(): Promise<void> {
  await Promise.all([
    load(),
    loadScanner(),
    loadClusters(),
  ]);
}

onMounted(async () => {
  //  到達経路の調査はクラスターへの問い合わせが数回走るので、
  //  検査の一覧と並行して取る。スケジュールの状況もここで取る。
  //  クラスター一覧はタブを開かないと使わないが、 ここで並行して取っても
  //  ハブタブの表示を妨げない。
  await Promise.all([load(), ensureExposure(), loadScanner(), loadClusters()]);
});
</script>

<style scoped>
.legend {
  display: flex;
  flex-wrap: wrap;
  gap: 8px 20px;
  margin-top: 8px;
  align-items: center;
}

.legend > span {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
</style>
