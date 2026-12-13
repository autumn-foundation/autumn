//! The ambient outbound HTTP interceptor layer.

#[cfg(feature = "oauth2")]
use std::sync::Arc;

#[cfg(feature = "oauth2")]
use crate::state::AppState;
#[cfg(feature = "oauth2")]
use http::Request;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

/// Tower [`Layer`](tower::Layer) installing the app's registered
/// [`HttpInterceptor`](crate::interceptor::HttpInterceptor) as the ambient
/// interceptor chain for outbound `reqwest` calls made during this request.
///
/// Hand-rolled rather than an `axum::middleware::from_fn_with_state` for the
/// reason #2214 documents: `from_fn` `Box::pin`s the async block it generates
/// on every request. `tokio::task_local!`'s `scope` returns a named
/// `TaskLocalFuture`, so the scoped branch needs no box either — and an app
/// with no interceptor registered (the common case) forwards the inner
/// service's future completely untouched.
///
/// Like [`crate::events::EventAppContextLayer`], the inner future is built
/// inside a `sync_scope` as well as polled inside a `scope`, so the synchronous
/// `Service::call` chain beneath this layer also sees the interceptors.
#[cfg(feature = "oauth2")]
#[derive(Clone)]
pub struct HttpInterceptorLayer {
    state: AppState,
}

#[cfg(feature = "oauth2")]
impl HttpInterceptorLayer {
    pub(crate) const fn new(state: AppState) -> Self {
        Self { state }
    }
}

#[cfg(feature = "oauth2")]
impl<S> tower::Layer<S> for HttpInterceptorLayer {
    type Service = HttpInterceptorService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        HttpInterceptorService {
            inner,
            state: self.state.clone(),
        }
    }
}

/// Tower [`Service`](tower::Service) produced by [`HttpInterceptorLayer`].
#[cfg(feature = "oauth2")]
#[derive(Clone)]
pub struct HttpInterceptorService<S> {
    inner: S,
    state: AppState,
}

#[cfg(feature = "oauth2")]
pin_project_lite::pin_project! {
    /// Future returned by [`HttpInterceptorService`].
    #[project = HttpInterceptorFutureProj]
    pub enum HttpInterceptorScopeFuture<F> {
        /// No interceptor registered: the inner service's own future.
        Plain {
            #[pin]
            inner: F,
        },
        /// The inner future, polled inside the interceptor task-local scope.
        Scoped {
            #[pin]
            inner: tokio::task::futures::TaskLocalFuture<
                Vec<Arc<dyn crate::interceptor::HttpInterceptor>>,
                F,
            >,
        },
    }
}

#[cfg(feature = "oauth2")]
impl<F: std::future::Future> std::future::Future for HttpInterceptorScopeFuture<F> {
    type Output = F::Output;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match self.project() {
            HttpInterceptorFutureProj::Plain { inner } => inner.poll(cx),
            HttpInterceptorFutureProj::Scoped { inner } => inner.poll(cx),
        }
    }
}

#[cfg(feature = "oauth2")]
impl<S, ReqBody> tower::Service<Request<ReqBody>> for HttpInterceptorService<S>
where
    S: tower::Service<Request<ReqBody>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = HttpInterceptorScopeFuture<S::Future>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        use crate::interceptor::{ACTIVE_HTTP_INTERCEPTORS, HttpInterceptor};
        let Some(interceptor_arc) = self.state.extension::<Arc<dyn HttpInterceptor>>() else {
            return HttpInterceptorScopeFuture::Plain {
                inner: self.inner.call(req),
            };
        };
        let interceptors = vec![(*interceptor_arc).clone()];
        let inner =
            ACTIVE_HTTP_INTERCEPTORS.sync_scope(interceptors.clone(), || self.inner.call(req));
        HttpInterceptorScopeFuture::Scoped {
            inner: ACTIVE_HTTP_INTERCEPTORS.scope(interceptors, inner),
        }
    }
}
