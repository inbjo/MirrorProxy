import { Alert, Modal } from 'antd'
import { CirclePause } from 'lucide-react'
import { type Locale, type ProxyPauseConfig, type PublicConfig } from '../types'

export const DEFAULT_PROXY_PAUSE_REASON_ZH = '管理员已临时关闭代理功能，请稍后访问!'
export const DEFAULT_PROXY_PAUSE_REASON_EN = 'The administrator has temporarily disabled proxy services. Please try again later.'

export function effectiveProxyPauseReason(pause: ProxyPauseConfig | undefined, locale: Locale) {
  const custom = pause?.reason?.trim()
  if (custom) return custom
  return locale === 'zh' ? DEFAULT_PROXY_PAUSE_REASON_ZH : DEFAULT_PROXY_PAUSE_REASON_EN
}

export function isPublicServiceStopped(pause: ProxyPauseConfig | undefined, quota: PublicConfig['quota']) {
  return Boolean(pause?.enabled) || (isPublicQuotaBlocked(quota) && quota.on_exceeded !== 'throttle')
}

export function PublicProxyPauseNotice({ pause, locale }: { pause?: ProxyPauseConfig; locale: Locale }) {
  if (!pause?.enabled) return null
  const zh = locale === 'zh'
  return <Alert
    className="public-quota-notice public-pause-notice"
    type="error"
    role="alert"
    aria-labelledby="public-proxy-pause-title"
    showIcon
    icon={<CirclePause size={28} aria-hidden="true" />}
    title={<><span className="public-quota-eyebrow">{zh ? '服务公告' : 'Service notice'}</span><h2 id="public-proxy-pause-title">{zh ? '代理服务已临时关闭' : 'Proxy service temporarily disabled'}</h2></>}
    description={<p>{effectiveProxyPauseReason(pause, locale)}</p>}
  />
}

export function PublicServicePauseNotice({ pause, quota, locale }: { pause?: ProxyPauseConfig; quota: PublicConfig['quota']; locale: Locale }) {
  if (isPublicServiceStopped(pause, quota)) {
    const zh = locale === 'zh'
    const manual = Boolean(pause?.enabled)
    const exhausted = quota.status === 'exhausted'
    const titleId = manual ? 'public-proxy-pause-title' : 'public-quota-title'
    const eyebrow = manual ? (zh ? '服务公告' : 'Service notice') : (zh ? '服务提示' : 'Service notice')
    const title = manual
      ? (zh ? '代理服务已临时关闭' : 'Proxy service temporarily disabled')
      : exhausted
        ? (zh ? '本月流量额度已用尽' : 'Monthly traffic limit reached')
        : (zh ? '代理流量额度暂不可用' : 'Proxy traffic allowance is temporarily unavailable')
    const description = manual
      ? effectiveProxyPauseReason(pause, locale)
      : exhausted
        ? (zh ? '本站代理下载已暂停。请于下月再试，或联系站点管理员。' : 'Proxy downloads are paused. Please try again next month or contact the site operator.')
        : (zh ? '本站代理请求暂时受限，请稍后重试或联系站点管理员。' : 'Proxy requests are temporarily limited. Please retry shortly or contact the site operator.')
    const footnote = manual
      ? (zh ? '服务恢复后，当前页面将自动解除提示。' : 'This notice clears automatically once proxy services resume.')
      : `${quota.month ? `${quota.month} · ` : ''}${quota.monthly_gb.toLocaleString(zh ? 'zh-CN' : 'en-US')} GB${zh ? '/月' : ' / month'} · ${zh ? '每月1号重置额度' : 'Quota resets on the 1st of each month'}`

    return <Modal
      open
      centered
      width={580}
      closable={false}
      keyboard={false}
      mask={{ closable: false }}
      styles={{ mask: { backdropFilter: 'blur(10px)', WebkitBackdropFilter: 'blur(10px)', background: 'rgba(0, 0, 0, 0.42)' } }}
      footer={null}
      className="consumer-modal public-service-pause-modal"
    >
      <div className="service-pause-sheet" role="alert" aria-labelledby={titleId}>
        <div className="service-pause-badge" aria-hidden="true">
          <CirclePause size={30} strokeWidth={1.8} />
        </div>
        <span className="service-pause-eyebrow">{eyebrow}</span>
        <h2 id={titleId} className="service-pause-title">{title}</h2>
        <p className="service-pause-message">{description}</p>
        <p className="service-pause-footnote">{footnote}</p>
      </div>
    </Modal>
  }
  return <PublicQuotaNotice quota={quota} locale={locale} />
}

export function isPublicQuotaBlocked(quota: PublicConfig['quota']) {
  return quota.enabled && (quota.status === 'exhausted' || quota.status === 'reserved')
}

export function PublicQuotaNotice({ quota, locale }: { quota: PublicConfig['quota']; locale: Locale }) {
  if (!isPublicQuotaBlocked(quota)) return null
  const zh = locale === 'zh'
  const exhausted = quota.status === 'exhausted'
  const throttled = quota.on_exceeded === 'throttle'
  return <Alert
    className="public-quota-notice"
    type="error"
    role="alert"
    aria-labelledby="public-quota-title"
    showIcon
    icon={<CirclePause size={28} aria-hidden="true" />}
    title={<><span className="public-quota-eyebrow">{zh ? '服务提示' : 'Service notice'}</span><h2 id="public-quota-title">{exhausted ? (zh ? '本月流量额度已用尽' : 'Monthly traffic limit reached') : (zh ? '代理流量额度暂不可用' : 'Proxy traffic allowance is temporarily unavailable')}</h2></>}
    description={<>
      <p>{exhausted
        ? (zh ? `本站代理${throttled ? '请求正在限流' : '下载已暂停'}。请于下月再试，或联系站点管理员。` : `Proxy ${throttled ? 'requests are rate limited' : 'downloads are paused'}. Please try again next month or contact the site operator.`)
        : (zh ? '本站代理请求暂时受限，请稍后重试或联系站点管理员。' : 'Proxy requests are temporarily limited. Please retry shortly or contact the site operator.')}</p>
      <p className="public-quota-detail">{quota.month ? `${quota.month} · ` : ''}{quota.monthly_gb.toLocaleString(zh ? 'zh-CN' : 'en-US')} GB{zh ? '/月' : ' / month'}<span aria-hidden="true"> · </span>{zh ? '每月1号重置额度' : 'Quota resets on the 1st of each month'}</p>
    </>}
  />
}
